//! The `config` part of tika-server's `/config` uploads: a parse context in Tika's JSON, of
//! which dijo applies the content handler and the tesseract languages and output type, decides
//! by itself when and how to OCR, and refuses the rest.

use dijo_core::OcrOutputType;
use serde_json::{Map, Value};

use super::output::Handler;

const HANDLER_FACTORY: &str = "basic-content-handler-factory";
const HANDLER_TYPE: &str = "type";
const TESSERACT: &str = "tesseract-ocr-parser";
const TESSERACT_LANGUAGE: &str = "language";
const TESSERACT_OUTPUT_TYPE: &str = "outputType";
/// The settings of `TesseractOCRConfig` dijo applies.
const TESSERACT_APPLIED: &[&str] = &[TESSERACT_LANGUAGE, TESSERACT_OUTPUT_TYPE];
/// The settings of `TesseractOCRConfig` that tune when and how Tika OCRs an image and when it
/// gives up, which dijo decides by itself: it OCRs only the images and pages without usable
/// text, prepares them as it sees fit, and stops at `--timeout`.
const TESSERACT_DECIDED_BY_DIJO: &[&str] = &[
    "skipOcr",
    "minFileSizeToOcr",
    "maxFileSizeToOcr",
    "timeoutMillis",
    "pageSegMode",
    "preserveInterwordSpacing",
    "enableImagePreprocessing",
    "applyRotation",
    "density",
    "depth",
    "colorspace",
    "filter",
    "resize",
    "preloadLangs",
];
/// The components whose settings tune when and how Tika OCRs a PDF or an image and when it
/// gives up, which dijo decides by itself: it OCRs only the images and pages without usable
/// text, and stops at `--timeout`.
const DECIDED_BY_DIJO: &[&str] = &["pdf-parser", "timeout-limits"];

/// What a request's configuration asks of the extraction.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RequestConfig {
    pub handler: Option<Handler>,
    pub ocr_language: Option<String>,
    pub ocr_output: OcrOutputType,
}

/// The configuration a `config` part holds, or why it is refused.
pub fn parse(json: &[u8]) -> Result<RequestConfig, String> {
    let root: Value = serde_json::from_slice(json)
        .map_err(|error| format!("Could not resolve the request config: {error}"))?;
    let Value::Object(components) = root else {
        return Err("Could not resolve the request config: it is not a JSON object".to_string());
    };
    let mut config = RequestConfig::default();
    for (name, settings) in &components {
        let settings = settings.as_object().ok_or_else(|| {
            format!("Could not resolve the request config: {name} is not a JSON object")
        })?;
        match name.as_str() {
            HANDLER_FACTORY => config.handler = Some(handler(settings)?),
            TESSERACT => {
                refuse_unsupported_tesseract_settings(settings)?;
                config.ocr_language = ocr_language(settings)?;
                config.ocr_output = ocr_output(settings)?;
            }
            name if DECIDED_BY_DIJO.contains(&name) => {}
            name => return Err(format!("The Tika config component {name} is not supported")),
        }
    }
    Ok(config)
}

fn handler(settings: &Map<String, Value>) -> Result<Handler, String> {
    if let Some(key) = settings.keys().find(|key| *key != HANDLER_TYPE) {
        return Err(format!(
            "The setting {key} of {HANDLER_FACTORY} is not supported"
        ));
    }
    let name = settings
        .get(HANDLER_TYPE)
        .ok_or_else(|| format!("{HANDLER_FACTORY} names no {HANDLER_TYPE}"))?
        .as_str()
        .ok_or_else(|| format!("The {HANDLER_TYPE} of {HANDLER_FACTORY} is not a string"))?;
    Handler::named(name).map_err(|unknown| unknown.to_string())
}

/// Refuses the first of tesseract's `settings` that dijo neither applies nor decides by itself,
/// naming the ones it accepts.
fn refuse_unsupported_tesseract_settings(settings: &Map<String, Value>) -> Result<(), String> {
    let accepted = || TESSERACT_APPLIED.iter().chain(TESSERACT_DECIDED_BY_DIJO);
    let Some(key) = settings
        .keys()
        .find(|key| !accepted().any(|accepted| accepted == key))
    else {
        return Ok(());
    };
    Err(format!(
        "The setting {key} of {TESSERACT} is not supported; the supported settings are {}",
        accepted().copied().collect::<Vec<_>>().join(", ")
    ))
}

/// The tesseract languages `settings` name.
fn ocr_language(settings: &Map<String, Value>) -> Result<Option<String>, String> {
    settings
        .get(TESSERACT_LANGUAGE)
        .map(|language| {
            language
                .as_str()
                .ok_or_else(|| format!("The {TESSERACT_LANGUAGE} of {TESSERACT} is not a string"))
                .and_then(crate::settings::ocr_language)
        })
        .transpose()
}

/// How `settings` ask tesseract's reading to be written, as text unless they name a type.
fn ocr_output(settings: &Map<String, Value>) -> Result<OcrOutputType, String> {
    let Some(value) = settings.get(TESSERACT_OUTPUT_TYPE) else {
        return Ok(OcrOutputType::default());
    };
    let name = value
        .as_str()
        .ok_or_else(|| format!("The {TESSERACT_OUTPUT_TYPE} of {TESSERACT} is not a string"))?;
    name.parse().map_err(|_| {
        format!(
            "The {TESSERACT_OUTPUT_TYPE} {name} of {TESSERACT} is not one of {}",
            OcrOutputType::names().join(", ")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_configurations_kontainer_sends_are_read() {
        assert_eq!(
            parse(
                br#"{"pdf-parser": {"pages": {"text": "EXTRACT"}},
                     "timeout-limits": {"totalTaskTimeoutMillis": 120000, "progressTimeoutMillis": 120000}}"#
            ),
            Ok(RequestConfig::default())
        );
        assert_eq!(
            parse(
                br#"{"tesseract-ocr-parser": {"language": "eng+dan"}, "pdf-parser": {"pages": {"render": {"dpi": 150}}}}"#
            ),
            Ok(RequestConfig {
                handler: None,
                ocr_language: Some("eng+dan".to_string()),
                ocr_output: OcrOutputType::Txt,
            })
        );
        assert_eq!(
            parse(br#"{"tesseract-ocr-parser": {"skipOcr": true}}"#),
            Ok(RequestConfig::default())
        );
        assert_eq!(
            parse(br#"{"tesseract-ocr-parser": {"language": "dan", "minFileSizeToOcr": 100000}}"#),
            Ok(RequestConfig {
                handler: None,
                ocr_language: Some("dan".to_string()),
                ocr_output: OcrOutputType::Txt,
            })
        );
    }

    #[test]
    fn the_content_handler_is_named_as_tika_names_it() {
        assert_eq!(
            parse(br#"{"basic-content-handler-factory": {"type": "MARKDOWN"}}"#),
            Ok(RequestConfig {
                handler: Some(Handler::Markdown),
                ocr_language: None,
                ocr_output: OcrOutputType::Txt,
            })
        );
        assert_eq!(
            parse(br#"{"basic-content-handler-factory": {"type": "body"}}"#)
                .map(|config| config.handler),
            Ok(Some(Handler::Body))
        );
        assert!(parse(br#"{"basic-content-handler-factory": {"type": "bogus"}}"#).is_err());
        assert!(parse(br#"{"basic-content-handler-factory": {"writeLimit": 5}}"#).is_err());
    }

    #[test]
    fn the_ocr_output_type_is_named_as_tika_names_it() {
        assert_eq!(
            parse(
                br#"{"tesseract-ocr-parser": {"outputType": "HOCR", "language": "dan+eng"},
                     "timeout-limits": {"totalTaskTimeoutMillis": 120000, "progressTimeoutMillis": 120000}}"#
            ),
            Ok(RequestConfig {
                handler: None,
                ocr_language: Some("dan+eng".to_string()),
                ocr_output: OcrOutputType::Hocr,
            })
        );
        assert_eq!(
            parse(br#"{"tesseract-ocr-parser": {"outputType": "txt"}}"#)
                .map(|config| config.ocr_output),
            Ok(OcrOutputType::Txt)
        );
        assert_eq!(
            parse(br#"{"tesseract-ocr-parser": {"outputType": "ALTO"}}"#),
            Err("The outputType ALTO of tesseract-ocr-parser is not one of TXT, HOCR".to_string())
        );
        assert!(parse(br#"{"tesseract-ocr-parser": {"outputType": 1}}"#).is_err());
    }

    #[test]
    fn the_tesseract_settings_dijo_decides_by_itself_are_accepted_and_ignored() {
        for key in TESSERACT_DECIDED_BY_DIJO {
            let json = format!(r#"{{"tesseract-ocr-parser": {{"{key}": 1, "language": "eng"}}}}"#);
            assert_eq!(
                parse(json.as_bytes()),
                Ok(RequestConfig {
                    handler: None,
                    ocr_language: Some("eng".to_string()),
                    ocr_output: OcrOutputType::Txt,
                }),
                "{key}"
            );
        }
    }

    #[test]
    fn the_tesseract_settings_dijo_cannot_honour_are_refused_by_name() {
        let supported = "language, outputType, skipOcr, minFileSizeToOcr, maxFileSizeToOcr, \
                         timeoutMillis, pageSegMode, preserveInterwordSpacing, \
                         enableImagePreprocessing, applyRotation, density, depth, colorspace, \
                         filter, resize, preloadLangs";
        for key in [
            "otherTesseractConfig",
            "pageSeparator",
            "inlineContent",
            "tesseractPath",
            "tessdataPath",
            "imageMagickPath",
            "bogus",
        ] {
            let json = format!(r#"{{"tesseract-ocr-parser": {{"language": "eng", "{key}": ""}}}}"#);
            assert_eq!(
                parse(json.as_bytes()),
                Err(format!(
                    "The setting {key} of tesseract-ocr-parser is not supported; the supported \
                     settings are {supported}"
                )),
            );
        }
    }

    #[test]
    fn what_dijo_cannot_honour_is_refused() {
        assert_eq!(
            parse(br#"{"unpack-config": {}}"#),
            Err("The Tika config component unpack-config is not supported".to_string())
        );
        assert!(parse(br#"{"tesseract-ocr-parser": {"language": "klingon"}}"#).is_err());
        assert!(parse(br#"{"pdf-parser": 1}"#).is_err());
        assert!(parse(b"[]").is_err());
        assert!(parse(b"{").is_err());
    }
}
