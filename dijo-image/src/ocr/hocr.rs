//! What OCR read, written as tesseract's hOCR renderer writes it and Tika's `TesseractOCRParser`
//! passes it into the document with the `HOCR` output type: the page, its blocks, their
//! paragraphs, their lines and their words, each with the area it lies in on the image and each
//! word with its confidence.

use std::fmt::Write as _;
use std::num::NonZeroU32;

use super::tesseract::{Area, Reading, TextKind};
use crate::formats::xhtml::{Stop, Xhtml};

/// Writes a reading of page `page` of an image, or of a rendered page of a PDF, as hOCR.
pub(crate) fn write(xhtml: &mut Xhtml, reading: &Reading, page: NonZeroU32) -> Result<(), Stop> {
    let (width, height) = reading.extent;
    let mut ids = Ids {
        page,
        counts: [0; ELEMENTS],
    };
    xhtml.start_element_with(
        "div",
        &[
            ("class", "ocr_page"),
            ("id", &format!("page_{page}")),
            (
                "title",
                &format!("bbox 0 0 {width} {height}; ppageno {}", page.get() - 1),
            ),
        ],
    )?;
    for block in &reading.blocks {
        start(
            xhtml,
            "div",
            "ocr_carea",
            &ids.next(Element::Block),
            block.area,
            None,
        )?;
        let line_class = line_class(block.kind);
        for paragraph in &block.paragraphs {
            start(
                xhtml,
                "p",
                "ocr_par",
                &ids.next(Element::Paragraph),
                paragraph.area,
                None,
            )?;
            for line in &paragraph.lines {
                start(
                    xhtml,
                    "span",
                    line_class,
                    &ids.next(Element::Line),
                    line.area,
                    None,
                )?;
                for word in &line.words {
                    let id = ids.next(Element::Word);
                    start(
                        xhtml,
                        "span",
                        "ocrx_word",
                        &id,
                        word.area,
                        Some(word.confidence),
                    )?;
                    xhtml.characters(&word.text)?;
                    xhtml.end_element("span")?;
                    xhtml.ignorable_whitespace(" ")?;
                }
                xhtml.end_element("span")?;
                xhtml.ignorable_whitespace("\n")?;
            }
            xhtml.end_element("p")?;
        }
        xhtml.end_element("div")?;
    }
    xhtml.end_element("div")
}

/// The class of the lines of a block of a kind, as tesseract's hOCR renderer names it.
fn line_class(kind: TextKind) -> &'static str {
    match kind {
        TextKind::Heading => "ocr_header",
        TextKind::Pullout => "ocr_textfloat",
        TextKind::Caption => "ocr_caption",
        TextKind::Flowing | TextKind::Table => "ocr_line",
    }
}

/// Starts an element of an hOCR `class`, with its `id`, and its area and the confidence of a word
/// in its title.
fn start(
    xhtml: &mut Xhtml,
    name: &str,
    class: &str,
    id: &str,
    area: Area,
    confidence: Option<i32>,
) -> Result<(), Stop> {
    let mut title = format!(
        "bbox {} {} {} {}",
        area.left, area.top, area.right, area.bottom
    );
    if let Some(confidence) = confidence {
        write!(title, "; x_wconf {confidence}").expect("a String takes any text");
    }
    xhtml.start_element_with(name, &[("class", class), ("id", id), ("title", &title)])
}

/// The elements of a page that hOCR numbers.
#[derive(Debug, Clone, Copy)]
enum Element {
    Block,
    Paragraph,
    Line,
    Word,
}

const ELEMENTS: usize = 4;

impl Element {
    /// The name its ids start with.
    fn name(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::Paragraph => "par",
            Self::Line => "line",
            Self::Word => "word",
        }
    }
}

/// The ids of the elements of a page, numbered from 1 for each kind, as tesseract's hOCR renderer
/// numbers them.
struct Ids {
    page: NonZeroU32,
    counts: [u32; ELEMENTS],
}

impl Ids {
    fn next(&mut self, element: Element) -> String {
        let count = &mut self.counts[element as usize];
        *count += 1;
        format!("{}_{}_{count}", element.name(), self.page)
    }
}
