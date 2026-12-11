use dijo_core::{
    Extractor, OcrOutputType, Password, PdfOcrStrategy, PdfParserConfig, TesseractOcrConfig,
};

use std::time::Duration;

use crate::cli::Ocr;
use crate::render::RenderOptions;

/// Under `--ocr auto`, a PDF page is OCRed when it has at most 10 characters (a scan), and its text
/// replaced by OCR text when more than half of its glyphs map to no text or the text it yields is
/// otherwise garbage. Tika's default counts unmapped glyphs absolutely,
/// more than 10 per page, which OCRs every page of an Arabic, Devanagari or Thai PDF: their
/// fonts map a whole cluster to its first glyph, so about a quarter of the glyphs map to nothing
/// even when the text is intact.
const AUTO_OCR_PAGES: &str = "50%,10";

/// An OCR language as `--ocr-lang` and the server's `ocr_lang` take it, or why it cannot be read
/// with: a model of it is not installed.
pub fn ocr_language(language: &str) -> Result<String, String> {
    dijo_core::check_ocr_language(language).map(|()| language.to_owned())
}

/// Builds the extractor for one set of extraction options, shared by the command line and the
/// server.
pub fn extractor(
    render: RenderOptions,
    ocr: Ocr,
    ocr_lang: Option<&str>,
    ocr_output: OcrOutputType,
    passwords: Vec<Password>,
    timeout: Option<Duration>,
) -> Extractor {
    let (strategy, skip_ocr) = match ocr {
        Ocr::Auto => (PdfOcrStrategy::AUTO, false),
        Ocr::Never => (PdfOcrStrategy::NO_OCR, true),
        Ocr::Always => (PdfOcrStrategy::OCR_AND_TEXT_EXTRACTION, false),
    };
    let ocr_config = TesseractOcrConfig::new()
        .set_skip_ocr(skip_ocr)
        .set_language(ocr_lang.unwrap_or(TesseractOcrConfig::AUTO_LANGUAGE))
        .set_output_type(ocr_output);
    let extractor = Extractor::new()
        .set_passwords(passwords)
        .set_xml_output(render.needs_xhtml())
        .set_pdf_config(
            PdfParserConfig::new()
                .set_ocr_strategy(strategy)
                .set_ocr_strategy_auto(AUTO_OCR_PAGES)
                .set_reading_order(render.reads_in_reading_order())
                .set_extract_bookmarks_text(render.keeps_bookmarks())
                .set_extract_link_targets(render.keeps_link_targets()),
        )
        .set_ocr_config(ocr_config);
    match timeout {
        Some(timeout) => extractor.set_timeout(timeout),
        None => extractor,
    }
}
