//! Our Java `OcrImages`: corrections that make an image readable for OCR, judged on its grey
//! levels: the orientation recorded in its EXIF data, the small rotation of a page scanned or
//! photographed slightly askew, which breaks tesseract's layout analysis already at a few
//! degrees, text too small for tesseract, as in screenshots and low-resolution scans, light text
//! on a dark ground, specks, faint marks, and lighting too uneven for a single binarisation
//! threshold. Turning and rotating keep the colours of an image ([`Bitmap`]); the other
//! corrections make it grey.

use std::ops::Range;

use image::GrayImage;

use super::bitmap::Bitmap;

const ANALYSIS_SIZE: u32 = 1200;
const MAX_SKEW_DEGREES: f64 = 10.0;
const COARSE_STEP_DEGREES: f64 = 0.25;
const FINE_STEP_DEGREES: f64 = 0.05;
const MIN_CORRECTION_DEGREES: f64 = 0.3;
const MIN_SHARPNESS_GAIN: f64 = 1.05;
const CURL_STRIPS: u32 = 4;
const MIN_LINE_PIXELS: usize = 20;
const MAX_LINE_PIXELS: usize = 40;
const TARGET_LINE_PIXELS: f64 = 32.0;
const MIN_MEASURED_LINES: usize = 3;
const MIN_LINE_ASPECT: usize = 4;
const MAX_LINE_SHARE_OF_HEIGHT: usize = 10;
const MAX_UPSCALE: f64 = 4.0;
const MIN_INK_RUN_PIXELS: usize = 3;
const LIGHTING_TILES: u32 = 8;
const BACKGROUND_PERCENTILE: f64 = 0.9;
const UNEVEN_BACKGROUND_LEVELS: u32 = 48;
const BACKGROUND_BLOCK_PIXELS: u32 = 16;
const BACKGROUND_CLOSING_BLOCKS: usize = 2;
const MIN_INVERTED_DARK_PERCENT: u64 = 85;
const REVERSED_WIDTH_SHARE: usize = 20;
const MIN_REVERSED_HEIGHT_PIXELS: usize = 12;
const MAX_REVERSED_AREA_PERCENT: usize = 50;
const MIN_REVERSED_FILL_PERCENT: usize = 60;
const MAX_REVERSED_NOTCH_PERCENT: usize = 5;
const MIN_GLYPH_HEIGHT_PIXELS: usize = 4;
const MIN_SPECKLE_PERCENT: u64 = 2;
const INK_PERCENTILE: f64 = 0.005;
const FAINT_PERCENT: u32 = 72;
const MIN_STAINED_PERCENT: u64 = 5;
const WHITE: u8 = 255;

/// An EXIF orientation, 2 to 8, which turns or mirrors the image it is recorded in; 1 needs
/// nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Orientation(u8);

impl Orientation {
    /// The orientation a TIFF or EXIF orientation value records, when it needs anything done.
    pub(crate) fn parse(value: &str) -> Option<Self> {
        Self::of(value.trim().parse().ok()?)
    }

    /// The orientation of the value 1 to 8, when it needs anything done.
    pub(crate) fn of(value: u32) -> Option<Self> {
        match value {
            2..=8 => Some(Self(value as u8)),
            _ => None,
        }
    }

    /// The orientation that takes an image turned by this one back: a quarter turn the other
    /// way for 6 and 8; the others undo themselves.
    pub(crate) fn undone(self) -> Self {
        match self.0 {
            6 => Self(8),
            8 => Self(6),
            value => Self(value),
        }
    }

    pub(crate) fn value(self) -> u8 {
        self.0
    }

    /// Whether the orientation swaps the image's width and height.
    pub(crate) fn swaps_sides(self) -> bool {
        matches!(self.0, 5..=8)
    }

    /// The point of an image of `width` by `height` pixels that a point of the image oriented
    /// so lies at, both by the edges of their pixels.
    pub(crate) fn source_point(
        self,
        (x, y): (f64, f64),
        (width, height): (u32, u32),
    ) -> (f64, f64) {
        let (width, height) = (f64::from(width), f64::from(height));
        match self.0 {
            5..=8 => {
                let across = matches!(self.0, 6 | 7);
                let down = matches!(self.0, 7 | 8);
                (
                    if down { width - y } else { y },
                    if across { height - x } else { x },
                )
            }
            value => {
                let across = matches!(value, 2 | 3);
                let down = matches!(value, 3 | 4);
                (
                    if across { width - x } else { x },
                    if down { height - y } else { y },
                )
            }
        }
    }

    /// The orientation that turns an image clockwise by quarter turns, when it turns it at all.
    pub(crate) fn clockwise(quarter_turns: u8) -> Option<Self> {
        match quarter_turns % 4 {
            1 => Some(Self(6)),
            2 => Some(Self(3)),
            3 => Some(Self(8)),
            _ => None,
        }
    }
}

/// The angle, in degrees, by which the lines of text in an image are rotated, or 0 when no
/// rotation clearly lines them up better, from its [`analysis`] copy. Found by projecting the
/// dark pixels of that reduced copy onto the vertical axis at candidate angles: text lines give
/// the sharpest profile when level.
pub(crate) fn skew_degrees(analysis: &GrayImage) -> f64 {
    let threshold = otsu_threshold(&histogram(analysis.as_raw()));
    Projection::of(analysis, threshold, 0..analysis.width())
        .map_or(0.0, |mut projection| projection.level_degrees())
}

/// How far, in degrees, the lines of text in an image bend across it, as the lines of a page
/// curling away from a photographing camera do, from its [`analysis`] copy: the spread of the
/// [`skew_degrees`] of those of its [`CURL_STRIPS`] side-by-side strips that hold at least half
/// their share of its ink. 0 when fewer than two do.
pub(crate) fn curl_degrees(analysis: &GrayImage) -> f64 {
    let width = analysis.width();
    let levels = analysis.as_raw();
    let threshold = otsu_threshold(&histogram(levels));
    let ink = levels
        .iter()
        .filter(|&&level| u32::from(level) < threshold)
        .count();
    let skews: Vec<f64> = (0..CURL_STRIPS)
        .filter_map(|strip| {
            let columns = width * strip / CURL_STRIPS..width * (strip + 1) / CURL_STRIPS;
            Projection::of(analysis, threshold, columns)
        })
        .filter(|projection| 2 * CURL_STRIPS as usize * projection.points.len() >= ink)
        .map(|mut projection| projection.level_degrees())
        .collect();
    let least = skews.iter().copied().fold(f64::INFINITY, f64::min);
    let most = skews.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    match skews.len() >= 2 {
        true => most - least,
        false => 0.0,
    }
}

/// The dark pixels of some columns of an image, to project onto the vertical axis.
struct Projection {
    points: Vec<(u32, u32)>,
    diagonal: i64,
    rows: Vec<u64>,
    across: Vec<f64>,
    down: Vec<f64>,
}

impl Projection {
    /// The pixels darker than `threshold` in `columns` of an image, each at its column within
    /// them, or none when there are none or they are most of those columns.
    fn of(analysis: &GrayImage, threshold: u32, columns: Range<u32>) -> Option<Self> {
        let height = analysis.height();
        let row = analysis.width() as usize;
        let (first, width) = (columns.start as usize, columns.len());
        let points: Vec<(u32, u32)> = analysis
            .as_raw()
            .chunks_exact(row)
            .enumerate()
            .flat_map(|(y, levels)| {
                levels[first..first + width]
                    .iter()
                    .enumerate()
                    .filter(|(_, &level)| u32::from(level) < threshold)
                    .map(move |(x, _)| (x as u32, y as u32))
            })
            .collect();
        if points.is_empty() || points.len() > width * height as usize / 2 {
            return None;
        }
        let diagonal = (width as f64).hypot(f64::from(height)).ceil() as i64;
        let rows_down = points.last().map_or(0, |&(_, y)| y as usize + 1);
        Some(Self {
            points,
            diagonal,
            rows: vec![0; (2 * diagonal + 1) as usize],
            across: vec![0.0; width],
            down: vec![0.0; rows_down],
        })
    }

    /// The angle, in degrees, by which the lines the points form are rotated, or 0 when no
    /// rotation within [`MAX_SKEW_DEGREES`] clearly lines them up better: the angle of the
    /// sharpest profile, searched in coarse steps and then in fine ones about the best.
    fn level_degrees(&mut self) -> f64 {
        let level = self.sharpness(0.0);
        let mut best = 0.0;
        let mut best_sharpness = level;
        let mut angle = -MAX_SKEW_DEGREES;
        while angle <= MAX_SKEW_DEGREES {
            let sharpness = self.sharpness(angle);
            if sharpness > best_sharpness {
                best = angle;
                best_sharpness = sharpness;
            }
            angle += COARSE_STEP_DEGREES;
        }
        let coarse = best;
        let mut angle = coarse - COARSE_STEP_DEGREES;
        while angle <= coarse + COARSE_STEP_DEGREES {
            let sharpness = self.sharpness(angle);
            if sharpness > best_sharpness {
                best = angle;
                best_sharpness = sharpness;
            }
            angle += FINE_STEP_DEGREES;
        }
        if best.abs() < MIN_CORRECTION_DEGREES || best_sharpness < level * MIN_SHARPNESS_GAIN {
            return 0.0;
        }
        best
    }

    /// How sharp the profile of the points projected onto the vertical axis at an angle is: the
    /// sum of the squared counts of its rows.
    fn sharpness(&mut self, degrees: f64) -> f64 {
        let (sin, cos) = degrees.to_radians().sin_cos();
        for (x, across) in self.across.iter_mut().enumerate() {
            *across = x as f64 * sin;
        }
        for (y, down) in self.down.iter_mut().enumerate() {
            *down = y as f64 * cos;
        }
        self.rows.fill(0);
        for &(x, y) in &self.points {
            let projected = self.down[y as usize] - self.across[x as usize];
            let row = projected.round() as i64 + self.diagonal;
            self.rows[row as usize] += 1;
        }
        self.rows
            .iter()
            .map(|&count| (count as f64) * (count as f64))
            .sum()
    }
}

/// How much to resize the image so its text lines are about [`TARGET_LINE_PIXELS`] pixels high:
/// enlarged when they are below [`MIN_LINE_PIXELS`], since tesseract reads small text poorly,
/// but no further than `max_pixels` allows, and, when `reduce` allows it, reduced when they are
/// above [`MAX_LINE_PIXELS`], since tesseract reads such text as well and faster once it is
/// smaller. The line height is only trusted for reducing when at least [`MIN_MEASURED_LINES`]
/// lines were measured, each under a tenth of the image's height: on an inverted page or one
/// with a dark border, every row holds ink. For enlarging, the line height is the median of the
/// runs that read as lines of text, their ink across [`MIN_LINE_ASPECT`] times as many columns
/// as their rows, of which there must be [`MIN_MEASURED_LINES`]: the specks and marks beside the
/// text of a page set solid, whose lines touch and read as a few runs of hundreds of rows, are
/// about as wide as they are high (#199), while small text beside photos, as in a screenshot,
/// outnumbers the photos' rows (#306). 1 when the image has no lines of text.
pub(crate) fn scale_factor(image: &Bitmap, max_pixels: u64, reduce: bool) -> f64 {
    let image = image.gray();
    let (width, height) = image.dimensions();
    let threshold = ink_threshold(&image);
    let runs = runs_of_ink(&image, threshold);
    let mut heights: Vec<usize> = runs.iter().map(Range::len).collect();
    if heights.is_empty() {
        return 1.0;
    }
    heights.sort_unstable();
    let median = heights[heights.len() / 2];
    if median > MAX_LINE_PIXELS {
        let measured = heights.len() >= MIN_MEASURED_LINES
            && heights[heights.len() - 1] * MAX_LINE_SHARE_OF_HEIGHT < height as usize;
        return if reduce && measured {
            TARGET_LINE_PIXELS / median as f64
        } else {
            1.0
        };
    }
    let mut columns = vec![false; width as usize];
    let mut lines: Vec<usize> = runs
        .iter()
        .filter(|run| {
            inked_columns(&image, threshold, run, &mut columns) >= MIN_LINE_ASPECT * run.len()
        })
        .map(Range::len)
        .collect();
    if lines.len() < MIN_MEASURED_LINES {
        return 1.0;
    }
    lines.sort_unstable();
    let line_height = lines[lines.len() / 2];
    if line_height >= MIN_LINE_PIXELS {
        return 1.0;
    }
    let wanted = MAX_UPSCALE.min(TARGET_LINE_PIXELS / line_height as f64);
    let allowed = (max_pixels as f64 / (u64::from(width) * u64::from(height)) as f64).sqrt();
    wanted.min(allowed).max(1.0)
}

/// How many pixels of each row of an image are ink.
pub(crate) fn ink_per_row(image: &GrayImage) -> Vec<usize> {
    let threshold = ink_threshold(image);
    image
        .as_raw()
        .chunks_exact(image.width() as usize)
        .map(|row| {
            row.iter()
                .filter(|&&level| u32::from(level) < threshold)
                .count()
        })
        .collect()
}

/// The grey level below which a pixel is ink.
fn ink_threshold(image: &GrayImage) -> u32 {
    otsu_threshold(&histogram(image.as_raw()))
}

/// How many columns hold ink in the rows `run`, `columns` marking them.
fn inked_columns(
    image: &GrayImage,
    threshold: u32,
    run: &Range<usize>,
    columns: &mut [bool],
) -> usize {
    columns.fill(false);
    let rows = image.as_raw().chunks_exact(image.width() as usize);
    for row in rows.skip(run.start).take(run.len()) {
        for (inked, &level) in columns.iter_mut().zip(row) {
            *inked |= u32::from(level) < threshold;
        }
    }
    columns.iter().filter(|&&inked| inked).count()
}

/// The runs of at least [`MIN_INK_RUN_PIXELS`] rows each holding a pixel darker than `threshold`.
fn runs_of_ink(image: &GrayImage, threshold: u32) -> Vec<Range<usize>> {
    runs_of_inked_rows(
        image
            .as_raw()
            .chunks_exact(image.width() as usize)
            .map(|row| row.iter().any(|&level| u32::from(level) < threshold)),
    )
}

/// The runs of at least [`MIN_INK_RUN_PIXELS`] rows each holding ink, of an image's rows told
/// inked or not from the top.
pub(crate) fn runs_of_inked_rows(inked: impl IntoIterator<Item = bool>) -> Vec<Range<usize>> {
    let mut runs = Vec::new();
    let mut start = 0;
    let mut rows = 0;
    for (y, inked) in inked.into_iter().enumerate() {
        rows = y + 1;
        if inked {
            continue;
        }
        if y - start >= MIN_INK_RUN_PIXELS {
            runs.push(start..y);
        }
        start = y + 1;
    }
    if rows - start >= MIN_INK_RUN_PIXELS {
        runs.push(start..rows);
    }
    runs
}

/// Whether the image is lit unevenly, as a photographed page in shadow is: whether the
/// background brightness of its regions differs by [`UNEVEN_BACKGROUND_LEVELS`] grey levels or
/// more. The background of a region is the brightness its lightest tenth of pixels reaches.
/// `analysis` is the image's [`analysis`] copy, which serves unless it is too small to cut into
/// the regions.
pub(crate) fn uneven_lighting(image: &Bitmap, analysis: &GrayImage) -> bool {
    if analysis.width() < LIGHTING_TILES || analysis.height() < LIGHTING_TILES {
        return lit_unevenly(&reduced(image, LIGHTING_TILES));
    }
    lit_unevenly(analysis)
}

/// [`uneven_lighting`] of a reduced copy of an image at least [`LIGHTING_TILES`] pixels on
/// either side.
fn lit_unevenly(analysis: &GrayImage) -> bool {
    let (width, height) = analysis.dimensions();
    let mut lightest = 0;
    let mut darkest = u32::from(WHITE);
    for tile_y in 0..LIGHTING_TILES {
        for tile_x in 0..LIGHTING_TILES {
            let mut histogram = [0u64; 256];
            let mut count = 0;
            for y in tile_y * height / LIGHTING_TILES..(tile_y + 1) * height / LIGHTING_TILES {
                for x in tile_x * width / LIGHTING_TILES..(tile_x + 1) * width / LIGHTING_TILES {
                    histogram[usize::from(analysis.get_pixel(x, y).0[0])] += 1;
                    count += 1;
                }
            }
            let background = percentile(&histogram, count, BACKGROUND_PERCENTILE);
            lightest = lightest.max(background);
            darkest = darkest.min(background);
        }
    }
    lightest - darkest >= UNEVEN_BACKGROUND_LEVELS
}

pub(crate) fn normalise_background(mut normalised: GrayImage) -> GrayImage {
    let (width, height) = normalised.dimensions();
    let background = resized(&block_background(&normalised), width, height);
    for (level, &paper) in normalised.iter_mut().zip(background.as_raw()) {
        let paper = u32::from(paper.max(1));
        *level = ((u32::from(*level) * u32::from(WHITE) + paper / 2) / paper).min(u32::from(WHITE))
            as u8;
    }
    normalised
}

fn block_background(image: &GrayImage) -> GrayImage {
    let (width, height) = image.dimensions();
    let blocks_wide = width.div_ceil(BACKGROUND_BLOCK_PIXELS);
    let blocks_high = height.div_ceil(BACKGROUND_BLOCK_PIXELS);
    let mut lightest = GrayImage::new(blocks_wide, blocks_high);
    let block_row_pixels = (width * BACKGROUND_BLOCK_PIXELS) as usize;
    for (blocks, rows) in lightest
        .chunks_exact_mut(blocks_wide as usize)
        .zip(image.chunks(block_row_pixels))
    {
        for row in rows.chunks_exact(width as usize) {
            for (block, pixels) in blocks
                .iter_mut()
                .zip(row.chunks(BACKGROUND_BLOCK_PIXELS as usize))
            {
                *block = pixels.iter().copied().fold(*block, u8::max);
            }
        }
    }
    let lightened = extremes(&lightest, BACKGROUND_CLOSING_BLOCKS, u8::max);
    extremes(&lightened, BACKGROUND_CLOSING_BLOCKS, u8::min)
}

fn extremes(image: &GrayImage, reach: usize, pick: fn(u8, u8) -> u8) -> GrayImage {
    let (width, height) = image.dimensions();
    let columns = width as usize;
    let rows = height as usize;
    let mut across = GrayImage::new(width, height);
    for (row, out) in image
        .chunks_exact(columns)
        .zip(across.chunks_exact_mut(columns))
    {
        for (x, level) in out.iter_mut().enumerate() {
            let window = &row[x.saturating_sub(reach)..(x + reach + 1).min(columns)];
            *level = window.iter().copied().fold(window[0], pick);
        }
    }
    let across = across.as_raw();
    let mut down = GrayImage::new(width, height);
    for (y, out) in down.chunks_exact_mut(columns).enumerate() {
        let window = y.saturating_sub(reach)..(y + reach + 1).min(rows);
        for (x, level) in out.iter_mut().enumerate() {
            *level = window
                .clone()
                .map(|row| across[row * columns + x])
                .fold(across[window.start * columns + x], pick);
        }
    }
    down
}

/// The level at or below which a share of the counted levels lies.
fn percentile(histogram: &[u64; 256], count: u64, share: f64) -> u32 {
    let wanted = (count as f64 * share).ceil() as u64;
    let mut seen = 0;
    for (level, &found) in histogram.iter().enumerate() {
        seen += found;
        if seen >= wanted {
            return level as u32;
        }
    }
    u32::from(WHITE)
}

/// The image, in grey, resized by a factor with bicubic interpolation (Keys' kernel with
/// a = -0.5, as Java2D interpolates), which keeps the strokes of letters sharp: each row is
/// resampled first, then each column of the result, the pixels beyond the edges taken as the
/// edge's.
pub(crate) fn scale(image: &Bitmap, factor: f64) -> GrayImage {
    let image = image.gray();
    let (scaled_width, scaled_height) = scaled_dimensions(image.dimensions(), factor);
    resized(&image, scaled_width, scaled_height)
}

/// The width and height of an image of `width` by `height` pixels scaled by `factor`.
pub(crate) fn scaled_dimensions((width, height): (u32, u32), factor: f64) -> (u32, u32) {
    let side = |side: u32| ((f64::from(side) * factor).round() as u32).max(1);
    (side(width), side(height))
}

pub(crate) fn resized(image: &GrayImage, scaled_width: u32, scaled_height: u32) -> GrayImage {
    let (width, height) = image.dimensions();
    let columns = Taps::bicubic(width, scaled_width);
    let rows = Taps::bicubic(height, scaled_height);
    let levels = image.as_raw();
    let mut widened = vec![0f32; scaled_width as usize * height as usize];
    for (row, out) in levels
        .chunks_exact(width as usize)
        .zip(widened.chunks_exact_mut(scaled_width as usize))
    {
        for (taps, out) in columns.iter().zip(out.iter_mut()) {
            *out = taps
                .sources
                .iter()
                .zip(taps.weights)
                .map(|(&source, weight)| weight * f32::from(row[source]))
                .sum();
        }
    }
    let mut scaled = GrayImage::new(scaled_width, scaled_height);
    let mut sums = vec![0f32; scaled_width as usize];
    for (taps, out) in rows
        .iter()
        .zip(scaled.chunks_exact_mut(scaled_width as usize))
    {
        sums.fill(0.0);
        for (&source, weight) in taps.sources.iter().zip(taps.weights) {
            let row = &widened[source * scaled_width as usize..][..scaled_width as usize];
            for (sum, &value) in sums.iter_mut().zip(row) {
                *sum += weight * value;
            }
        }
        for (pixel, sum) in out.iter_mut().zip(&sums) {
            *pixel = sum.round().clamp(0.0, 255.0) as u8;
        }
    }
    scaled
}

/// The four source pixels a resampled pixel is interpolated from, and their weights.
struct Taps {
    sources: [usize; 4],
    weights: [f32; 4],
}

impl Taps {
    const A: f64 = -0.5;

    /// The taps of each of `resized` pixels over `original` pixels.
    fn bicubic(original: u32, resized: u32) -> Vec<Taps> {
        let step = f64::from(original) / f64::from(resized);
        (0..resized)
            .map(|index| {
                let centre = (f64::from(index) + 0.5) * step - 0.5;
                let first = centre.floor() as i64 - 1;
                let mut sources = [0; 4];
                let mut weights = [0.0; 4];
                for tap in 0..4 {
                    let source = first + tap as i64;
                    sources[tap] = source.clamp(0, i64::from(original) - 1) as usize;
                    weights[tap] = Self::keys(centre - source as f64) as f32;
                }
                Taps { sources, weights }
            })
            .collect()
    }

    fn keys(distance: f64) -> f64 {
        let x = distance.abs();
        if x <= 1.0 {
            return ((Self::A + 2.0) * x - (Self::A + 3.0)) * x * x + 1.0;
        }
        if x < 2.0 {
            return ((Self::A * x - 5.0 * Self::A) * x + 8.0 * Self::A) * x - 4.0 * Self::A;
        }
        0.0
    }
}

/// The image in grey, reduced to at most [`ANALYSIS_SIZE`] pixels on its longer side, sampled
/// bilinearly as Java2D draws it: the copy the corrections judge the image by.
pub(crate) fn analysis(image: &Bitmap) -> GrayImage {
    reduced(image, 1)
}

/// [`analysis`], and to no fewer than `min_side` pixels on either side.
fn reduced(image: &Bitmap, min_side: u32) -> GrayImage {
    let (width, height) = image.dimensions();
    let scale = 1.0_f64.min(f64::from(ANALYSIS_SIZE) / f64::from(width.max(height)));
    let to_width = ((f64::from(width) * scale).round() as u32).max(min_side);
    let to_height = ((f64::from(height) * scale).round() as u32).max(min_side);
    image.gray_resized(to_width, to_height)
}

/// Whether an image is light text on a dark ground, as a negative or a slide is, from its
/// [`analysis`] copy: whether more than [`MIN_INVERTED_DARK_PERCENT`]% of it is darker than its
/// Otsu threshold. Pages photographed on a dark table or lying in shadow are dark in part, up to
/// about 70%.
pub(crate) fn inverted(analysis: &GrayImage) -> bool {
    let levels = analysis.as_raw();
    let threshold = otsu_threshold(&histogram(levels));
    let dark = levels
        .iter()
        .filter(|&&level| u32::from(level) < threshold)
        .count() as u64;
    dark * 100 > levels.len() as u64 * MIN_INVERTED_DARK_PERCENT
}

/// The grey levels of an image, every level inverted, dark for light.
pub(crate) fn invert(mut image: GrayImage) -> GrayImage {
    for level in image.iter_mut() {
        *level = !*level;
    }
    image
}

/// The dark ground of light text set in a page of dark text, as a banner, a table header or a
/// speech bubble is, in an image's [`analysis`] copy: the box of its columns and rows, and its
/// outline within the box, row by row, true where the ground or the text it encloses is, and the
/// mean grey levels of its ground and of its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Region {
    across: Range<usize>,
    down: Range<usize>,
    outline: Vec<bool>,
    ground: u8,
    text: u8,
}

struct Mark {
    across: Range<usize>,
    down: Range<usize>,
}

impl Mark {
    fn right_of(&self, other: &Mark) -> bool {
        self.across.start >= other.across.end
            && self.down.start < other.down.end
            && other.down.start < self.down.end
    }
}

fn neighbours(index: usize, width: usize, height: usize) -> [Option<usize>; 4] {
    let (x, y) = (index % width, index / width);
    [
        (x > 0).then(|| index - 1),
        (x + 1 < width).then(|| index + 1),
        (y > 0).then(|| index - width),
        (y + 1 < height).then(|| index + width),
    ]
}

fn flood(
    width: usize,
    height: usize,
    member: impl Fn(usize) -> bool,
    seeds: impl IntoIterator<Item = usize>,
    reached: &mut [bool],
) -> Vec<(Range<usize>, Range<usize>, usize)> {
    let mut pending = Vec::new();
    let mut groups = Vec::new();
    for seed in seeds {
        if reached[seed] || !member(seed) {
            continue;
        }
        reached[seed] = true;
        pending.push(seed);
        let (mut left, mut top) = (seed % width, seed / width);
        let (mut right, mut bottom) = (left, top);
        let mut cells = 0;
        while let Some(index) = pending.pop() {
            cells += 1;
            let (x, y) = (index % width, index / width);
            left = left.min(x);
            right = right.max(x);
            top = top.min(y);
            bottom = bottom.max(y);
            for neighbour in neighbours(index, width, height).into_iter().flatten() {
                if !reached[neighbour] && member(neighbour) {
                    reached[neighbour] = true;
                    pending.push(neighbour);
                }
            }
        }
        groups.push((left..right + 1, top..bottom + 1, cells));
    }
    groups
}

fn notches(outline: &[bool], width: usize) -> usize {
    outline
        .chunks_exact(width)
        .map(|row| {
            let first = row.iter().position(|&inside| inside);
            let last = row.iter().rposition(|&inside| inside);
            match (first, last) {
                (Some(first), Some(last)) => {
                    row[first..=last].iter().filter(|&&cell| !cell).count()
                }
                _ => 0,
            }
        })
        .sum()
}

fn transposed(grid: &[bool], width: usize) -> Vec<bool> {
    let height = grid.len() / width;
    (0..width)
        .flat_map(|x| (0..height).map(move |y| grid[y * width + x]))
        .collect()
}

impl Region {
    /// The dark ground that the box `across` by `down` bounds, of `pixels` dark pixels
    /// connected, when it is the ground of light text set in a page of dark text: at least a
    /// [`REVERSED_WIDTH_SHARE`]th as wide as the image and [`MIN_REVERSED_HEIGHT_PIXELS`] high,
    /// which no letter of the page's text is, at most [`MAX_REVERSED_AREA_PERCENT`]% of the image,
    /// unlike the dark ground around a page photographed on a table, and with an outline (the
    /// box but for the light that reaches in from its edges) that is at least
    /// [`MIN_REVERSED_FILL_PERCENT`]% dark, unlike the frame of a table, that the light cuts
    /// notches of at most [`MAX_REVERSED_NOTCH_PERCENT`]% of it into, unlike a word of bold text,
    /// and that encloses text: light marks, two of them side by side, and at least half of them
    /// [`MIN_GLYPH_HEIGHT_PIXELS`] high, unlike the specks and lines of a photo or a woodcut.
    /// Its outline may be round, as a speech bubble's, a button's or a sticker's is.
    fn reversed(
        analysis: &GrayImage,
        threshold: u32,
        across: Range<usize>,
        down: Range<usize>,
        pixels: usize,
    ) -> Option<Self> {
        let (width, height) = (analysis.width() as usize, analysis.height() as usize);
        let (columns, rows) = (across.len(), down.len());
        let area = columns * rows;
        if columns * REVERSED_WIDTH_SHARE < width
            || rows < MIN_REVERSED_HEIGHT_PIXELS
            || area * 100 > width * height * MAX_REVERSED_AREA_PERCENT
        {
            return None;
        }
        let levels = analysis.as_raw();
        let light: Vec<bool> = down
            .clone()
            .flat_map(|y| {
                levels[y * width + across.start..y * width + across.end]
                    .iter()
                    .map(|&level| u32::from(level) >= threshold)
            })
            .collect();
        let edges = (0..columns)
            .flat_map(|x| [x, (rows - 1) * columns + x])
            .chain((0..rows).flat_map(|y| [y * columns, y * columns + columns - 1]));
        let mut outside = vec![false; area];
        flood(columns, rows, |cell| light[cell], edges, &mut outside);
        let outline: Vec<bool> = outside.iter().map(|&cell| !cell).collect();
        let inside = outline.iter().filter(|&&cell| cell).count();
        if pixels * 100 < inside * MIN_REVERSED_FILL_PERCENT
            || (notches(&outline, columns) + notches(&transposed(&outline, columns), rows)) * 100
                > inside * MAX_REVERSED_NOTCH_PERCENT
        {
            return None;
        }
        let mean = |want_light: bool| {
            let (sum, count) = (0..area)
                .filter(|&cell| outline[cell] && light[cell] == want_light)
                .map(|cell| {
                    let (x, y) = (across.start + cell % columns, down.start + cell / columns);
                    u64::from(levels[y * width + x])
                })
                .fold((0, 0), |(sum, count), level| (sum + level, count + 1));
            (sum / u64::max(count, 1)) as u8
        };
        let (ground, text) = (mean(false), mean(true));
        let mut seen = outside;
        let marks: Vec<Mark> = flood(columns, rows, |cell| light[cell], 0..area, &mut seen)
            .into_iter()
            .map(|(across, down, _)| Mark { across, down })
            .collect();
        let mut glyphs: Vec<&Mark> = marks
            .iter()
            .filter(|mark| mark.down.len() >= MIN_GLYPH_HEIGHT_PIXELS)
            .collect();
        glyphs.sort_by_key(|mark| mark.across.start);
        let side_by_side = glyphs
            .iter()
            .enumerate()
            .any(|(index, left)| glyphs[index + 1..].iter().any(|right| right.right_of(left)));
        (glyphs.len() * 2 >= marks.len() && side_by_side).then_some(Self {
            across,
            down,
            outline,
            ground,
            text,
        })
    }
}

/// The regions of an image that are light text on a dark ground within a page of dark text on
/// a light one, from its [`analysis`] copy: the boxes of its connected dark pixels that are
/// [`Region::reversed`].
pub(crate) fn reversed_regions(analysis: &GrayImage) -> Vec<Region> {
    let (width, height) = (analysis.width() as usize, analysis.height() as usize);
    let levels = analysis.as_raw();
    let threshold = ink_threshold(analysis);
    let mut seen = vec![false; levels.len()];
    flood(
        width,
        height,
        |index| u32::from(levels[index]) < threshold,
        0..levels.len(),
        &mut seen,
    )
    .into_iter()
    .filter_map(|(across, down, pixels)| {
        Region::reversed(analysis, threshold, across, down, pixels)
    })
    .collect()
}

/// The grey levels of an image with those inside the outline of each region of its
/// [`analysis`] copy inverted, dark for light, and stretched so that the region's ground turns
/// white and its text black, as on the paper around it: only the pixels whose every part lies
/// within an outline, so none of the light ground around it is made dark.
pub(crate) fn invert_regions(
    mut image: GrayImage,
    analysis: &GrayImage,
    regions: &[Region],
) -> GrayImage {
    let width = image.width() as usize;
    let height = image.height() as usize;
    let across = f64::from(analysis.width()) / width as f64;
    let down = f64::from(analysis.height()) / height as f64;
    let covered = |index: usize, factor: f64| {
        (index as f64 * factor).floor() as usize..((index + 1) as f64 * factor).ceil() as usize
    };
    let columns: Vec<Range<usize>> = (0..width).map(|x| covered(x, across)).collect();
    let within = |cells: &Range<usize>, range: &Range<usize>| {
        range.start <= cells.start && cells.end <= range.end
    };
    for region in regions {
        let span = f64::from(region.text.saturating_sub(region.ground).max(1));
        let stretched: Vec<u8> = (0..=255u8)
            .map(|level| {
                let towards_ground = f64::from(region.text.saturating_sub(level)) / span;
                (towards_ground * f64::from(WHITE))
                    .round()
                    .min(f64::from(WHITE)) as u8
            })
            .collect();
        let outlined = |x: &Range<usize>, y: &Range<usize>| {
            y.clone().all(|row| {
                let start = (row - region.down.start) * region.across.len();
                x.clone()
                    .all(|column| region.outline[start + column - region.across.start])
            })
        };
        let first = (region.down.start as f64 / down).floor() as usize;
        let last = ((region.down.end as f64 / down).ceil() as usize).min(height);
        for (y, row) in image
            .chunks_exact_mut(width)
            .enumerate()
            .take(last)
            .skip(first)
        {
            let rows = covered(y, down);
            if !within(&rows, &region.down) {
                continue;
            }
            for (level, cells) in row.iter_mut().zip(&columns) {
                if within(cells, &region.across) && outlined(cells, &rows) {
                    *level = stretched[usize::from(*level)];
                }
            }
        }
    }
    image
}

/// Whether the grey levels of an image are speckled, as a fax or a noisy scan is: whether more
/// than [`MIN_SPECKLE_PERCENT`]% of its pixels darker than its Otsu threshold have no dark
/// neighbour. Clean scans down to 72 dpi have under 0.3% such pixels, and a fax-like scan 30% or
/// more, whose specks tesseract's Latin model reads as diacritics.
pub(crate) fn speckled(image: &GrayImage) -> bool {
    let (width, height) = image.dimensions();
    if width < 3 || height < 3 {
        return false;
    }
    let levels = image.as_raw();
    let threshold = otsu_threshold(&histogram(levels));
    let dark = |level: u8| u32::from(level) < threshold;
    let width = width as usize;
    let mut dark_pixels: u64 = 0;
    let mut isolated: u64 = 0;
    for y in 1..height as usize - 1 {
        let above = &levels[(y - 1) * width..][..width];
        let middle = &levels[y * width..][..width];
        let below = &levels[(y + 1) * width..][..width];
        for x in 1..width - 1 {
            if !dark(middle[x]) {
                continue;
            }
            dark_pixels += 1;
            let neighbours = above[x - 1..=x + 1]
                .iter()
                .chain(&below[x - 1..=x + 1])
                .chain([&middle[x - 1], &middle[x + 1]]);
            if !neighbours.into_iter().any(|&level| dark(level)) {
                isolated += 1;
            }
        }
    }
    isolated * 100 > dark_pixels * MIN_SPECKLE_PERCENT
}

/// The grey levels of an image with each pixel the median of its 3×3 neighbourhood, edges
/// repeated, which removes isolated specks and keeps strokes two pixels wide or more.
pub(crate) fn despeckle(image: &GrayImage) -> GrayImage {
    let (width, height) = image.dimensions();
    let levels = image.as_raw();
    let row_of = |y: i64| {
        let y = y.clamp(0, i64::from(height) - 1) as usize;
        &levels[y * width as usize..][..width as usize]
    };
    let mut despeckled = GrayImage::new(width, height);
    for (y, out) in despeckled.chunks_exact_mut(width as usize).enumerate() {
        let rows = [row_of(y as i64 - 1), row_of(y as i64), row_of(y as i64 + 1)];
        for (x, pixel) in out.iter_mut().enumerate() {
            let mut window = [0u8; 9];
            for (index, row) in rows.iter().enumerate() {
                for dx in 0..3 {
                    let column = (x as i64 + dx - 1).clamp(0, i64::from(width) - 1) as usize;
                    window[index * 3 + dx as usize] = row[column];
                }
            }
            window.sort_unstable();
            *pixel = window[4];
        }
    }
    despeckled
}

/// The grey levels of an image with every pixel lighter than [`FAINT_PERCENT`]% of the way from
/// its ink to its paper made white: faint marks, such as text showing through from the back of
/// the page, that tesseract's single threshold takes for ink between the words. Its ink is the
/// darkest half percent of its [`analysis`] copy and its paper the 90th percentile.
pub(crate) fn whiten_faint_marks(analysis: &GrayImage, mut image: GrayImage) -> GrayImage {
    let levels = analysis.as_raw();
    let faint = faint_level(&histogram(levels), levels.len() as u64);
    for level in image.iter_mut() {
        if u32::from(*level) >= faint {
            *level = WHITE;
        }
    }
    image
}

/// The grey level from which [`whiten_faint_marks`] makes marks white, of the histogram of the
/// `count` grey levels of an image's [`analysis`] copy.
fn faint_level(histogram: &[u64; 256], count: u64) -> u32 {
    let ink = percentile(histogram, count, INK_PERCENTILE);
    let paper = percentile(histogram, count, BACKGROUND_PERCENTILE);
    (ink as i64 + (paper as i64 - ink as i64) * i64::from(FAINT_PERCENT) / 100) as u32
}

/// Whether the paper of an image may be stained, or show the print on its back, in marks darker
/// than the faint ones [`whiten_faint_marks`] makes white: whether at least
/// [`MIN_STAINED_PERCENT`]% of its [`analysis`] copy lies between its Otsu threshold and that
/// faint level. Tesseract's threshold takes such marks for paper, until whitening the fainter
/// ones raises it and turns them into ink. Clean scans hold under 2% such pixels, the edges of
/// their letters, and old prints on tinted or yellowed paper that reads as well either way up to
/// 3.4%; a stained newspaper page 6.4%.
pub(crate) fn stained(analysis: &GrayImage) -> bool {
    let levels = analysis.as_raw();
    let histogram = histogram(levels);
    let count = levels.len() as u64;
    let threshold = otsu_threshold(&histogram) as usize;
    let faint = faint_level(&histogram, count) as usize;
    let between: u64 = histogram[threshold.min(faint)..faint].iter().sum();
    between * 100 >= count * MIN_STAINED_PERCENT
}

/// The count of each grey level.
pub(crate) fn histogram(levels: &[u8]) -> [u64; 256] {
    let mut histogram = [0u64; 256];
    for &level in levels {
        histogram[usize::from(level)] += 1;
    }
    histogram
}

/// Otsu's threshold of a histogram of grey levels: the levels below it are dark.
pub(crate) fn otsu_threshold(histogram: &[u64; 256]) -> u32 {
    let total: u64 = histogram.iter().sum();
    let sum_all: f64 = histogram
        .iter()
        .enumerate()
        .map(|(level, &count)| level as f64 * count as f64)
        .sum();
    let mut sum_background = 0.0;
    let mut weight_background: u64 = 0;
    let mut best_variance = -1.0;
    let mut threshold = 128;
    for (level, &count) in histogram.iter().enumerate() {
        weight_background += count;
        if weight_background == 0 {
            continue;
        }
        let weight_foreground = total - weight_background;
        if weight_foreground == 0 {
            break;
        }
        sum_background += level as f64 * count as f64;
        let mean_background = sum_background / weight_background as f64;
        let mean_foreground = (sum_all - sum_background) / weight_foreground as f64;
        let variance = weight_background as f64
            * weight_foreground as f64
            * (mean_background - mean_foreground)
            * (mean_background - mean_foreground);
        if variance > best_variance {
            best_variance = variance;
            threshold = level as u32 + 1;
        }
    }
    threshold
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use image::Luma;

    const SHADOWED_PAPER: u8 = 60;

    #[test]
    fn takes_paper_with_stains_darker_than_faint_marks_for_stained() {
        let page = |stain: u8| {
            GrayImage::from_fn(400, 300, |x, y| {
                Luma([match (y % 30 < 3, x < 200 && y < 150) {
                    (true, _) => 40,
                    (false, true) => stain,
                    (false, false) => 200,
                }])
            })
        };
        assert!(stained(&analysis(&Bitmap::Gray(page(140)))));
        assert!(!stained(&analysis(&Bitmap::Gray(page(200)))));
    }

    pub(crate) fn shadowed_page(width: u32, height: u32) -> Bitmap {
        Bitmap::Gray(GrayImage::from_fn(width, height, |x, y| {
            let inked = y % 40 < 6 && (50..width - 50).contains(&x) && x % 30 < 24;
            let paper = if x * 5 > width * 3 {
                SHADOWED_PAPER
            } else {
                WHITE
            };
            Luma([if inked { 0 } else { paper }])
        }))
    }

    const BANNER_ACROSS: Range<u32> = 40..360;
    const BANNER_DOWN: Range<u32> = 112..178;

    /// A page of dark text with a banner of light text on a dark ground.
    pub(crate) fn page_with_banner() -> Bitmap {
        Bitmap::Gray(GrayImage::from_fn(400, 300, |x, y| {
            let stroke = y % 20 < 6 && (60..340).contains(&x) && x % 12 < 9;
            let banner = BANNER_ACROSS.contains(&x) && BANNER_DOWN.contains(&y);
            Luma([if stroke == banner { WHITE } else { 0 }])
        }))
    }

    #[test]
    fn inverts_a_banner_of_light_text_on_a_dark_ground_and_nothing_around_it() {
        let page = page_with_banner();
        let analysis = analysis(&page);
        let regions = reversed_regions(&analysis);
        assert_eq!(boxes(&regions), [(40..360, 112..178)]);
        let original = page.gray();
        let inverted = invert_regions(original.clone().into_owned(), &analysis, &regions);
        for (x, y, level) in inverted.enumerate_pixels() {
            let banner = BANNER_ACROSS.contains(&x) && BANNER_DOWN.contains(&y);
            let was = original.get_pixel(x, y).0[0];
            assert_eq!(level.0[0], if banner { !was } else { was }, "{x}, {y}");
        }
    }

    fn boxes(regions: &[Region]) -> Vec<(Range<usize>, Range<usize>)> {
        regions
            .iter()
            .map(|region| (region.across.clone(), region.down.clone()))
            .collect()
    }

    const BUBBLE_GROUND: u8 = 120;

    /// Light strokes the size of letters, three lines of them, in the box `across` by `down`.
    fn letter(x: u32, y: u32, across: &Range<u32>, down: &Range<u32>) -> bool {
        across.contains(&x) && down.contains(&y) && (y - down.start) % 30 < 14 && x % 16 < 10
    }

    fn within_ellipse(x: u32, y: u32, centre: (u32, u32), radii: (u32, u32)) -> bool {
        let dx = (f64::from(x) - f64::from(centre.0)) / f64::from(radii.0);
        let dy = (f64::from(y) - f64::from(centre.1)) / f64::from(radii.1);
        dx * dx + dy * dy <= 1.0
    }

    fn within_rounded(x: u32, y: u32, across: &Range<u32>, down: &Range<u32>, radius: u32) -> bool {
        if !across.contains(&x) || !down.contains(&y) {
            return false;
        }
        let cx = x.clamp(across.start + radius, across.end - 1 - radius);
        let cy = y.clamp(down.start + radius, down.end - 1 - radius);
        let (dx, dy) = (x.abs_diff(cx), y.abs_diff(cy));
        dx * dx + dy * dy <= radius * radius
    }

    #[test]
    fn inverts_light_text_in_a_round_bubble_and_none_of_the_light_around_it() {
        let rounded = GrayImage::from_fn(600, 400, |x, y| {
            let bubble = within_rounded(x, y, &(60..400), &(60..220), 40);
            let text = letter(x, y, &(100..360), &(90..190));
            Luma([if bubble && !text {
                BUBBLE_GROUND
            } else {
                WHITE
            }])
        });
        let elliptical = GrayImage::from_fn(600, 400, |x, y| {
            let bubble = within_ellipse(x, y, (300, 200), (220, 110));
            let text = letter(x, y, &(170..430), &(150..250));
            Luma([if bubble && !text {
                BUBBLE_GROUND
            } else {
                WHITE
            }])
        });
        for (image, bubble) in [
            (rounded, (60..400, 60..220)),
            (elliptical, (80..521, 90..311)),
        ] {
            let regions = reversed_regions(&image);
            assert_eq!(boxes(&regions), std::slice::from_ref(&bubble));
            let inverted = invert_regions(image.clone(), &image, &regions);
            let (across, down) = bubble;
            for (x, y, level) in inverted.enumerate_pixels() {
                let was = image.get_pixel(x, y).0[0];
                let outlined = {
                    let region = &regions[0];
                    let (x, y) = (x as usize, y as usize);
                    across.contains(&x)
                        && down.contains(&y)
                        && region.outline[(y - down.start) * across.len() + x - across.start]
                };
                let expected = match (outlined, was) {
                    (false, _) => was,
                    (true, WHITE) => 0,
                    (true, _) => WHITE,
                };
                assert_eq!(level.0[0], expected, "{x}, {y}");
            }
            assert_eq!(
                inverted.get_pixel(across.start as u32, down.start as u32).0[0],
                WHITE
            );
        }
    }

    #[test]
    fn inverts_no_bold_letters_nor_photo() {
        let touching_rings = GrayImage::from_fn(600, 400, |x, y| {
            let ring = |cx| {
                within_ellipse(x, y, (cx, 200), (60, 60))
                    && !within_ellipse(x, y, (cx, 200), (24, 24))
            };
            Luma([if ring(200) || ring(318) { 0 } else { WHITE }])
        });
        let photo = GrayImage::from_fn(600, 400, |x, y| {
            let inside = (100..400).contains(&x) && (100..300).contains(&y);
            let speck = (x * 7 + y * 13) % 23 == 0 || (x / 3 * 5 + y / 2 * 11) % 41 == 0;
            Luma([if inside && !speck { 40 } else { WHITE }])
        });
        for image in [touching_rings, photo] {
            assert_eq!(reversed_regions(&image), []);
        }
    }

    #[test]
    fn inverts_no_bold_word_table_frame_or_ground_around_a_photographed_page() {
        let bold_words = GrayImage::from_fn(400, 300, |x, y| {
            let word = (40..120).contains(&x) && (100..124).contains(&y);
            let between_ascenders = y < 106 && x % 10 >= 3;
            Luma([if word && !between_ascenders { 0 } else { WHITE }])
        });
        let table = GrayImage::from_fn(400, 300, |x, y| {
            let inside = (40..360).contains(&x) && (60..240).contains(&y);
            let within_frame = (44..356).contains(&x) && (64..236).contains(&y);
            Luma([if inside && !within_frame { 0 } else { WHITE }])
        });
        let photographed = GrayImage::from_fn(400, 300, |x, y| {
            let page = (40..360).contains(&x) && (30..270).contains(&y);
            let stroke = page && y % 20 < 6 && (60..340).contains(&x) && x % 12 < 9;
            Luma([if page && !stroke { WHITE } else { 40 }])
        });
        for image in [bold_words, table, photographed] {
            assert_eq!(reversed_regions(&image), []);
        }
    }

    #[test]
    fn normalises_the_background_of_a_page_in_shadow() {
        let page = shadowed_page(800, 600);
        assert!(uneven_lighting(&page, &analysis(&page)));
        let normalised = normalise_background(page.gray().into_owned());
        let paper_in_shadow = normalised.get_pixel(700, 20).0[0];
        let ink_in_shadow = normalised.get_pixel(700, 2).0[0];
        assert!(paper_in_shadow >= 250, "{paper_in_shadow}");
        assert_eq!(ink_in_shadow, 0);
        let normalised = Bitmap::Gray(normalised);
        assert!(!uneven_lighting(&normalised, &analysis(&normalised)));
    }

    #[test]
    fn judges_the_lighting_by_the_analysis_copy_as_by_its_own() {
        for (width, height) in [
            (800, 600),
            (3000, 7),
            (7, 3000),
            (2400, 16),
            (1300, 9),
            (5, 3),
            (8, 8),
            (9, 7),
            (1, 1),
        ] {
            let page = Bitmap::Gray(GrayImage::from_fn(width, height, |x, y| {
                Luma([match (x * 5 > width * 3, (x + y) % 9 == 0) {
                    (_, true) => 0,
                    (true, false) => SHADOWED_PAPER,
                    (false, false) => WHITE,
                }])
            }));
            let colour = Bitmap::Rgb(image::RgbImage::from_fn(width, height, |x, y| {
                image::Rgb([
                    (x * 7 % 256) as u8,
                    (y * 3 % 256) as u8,
                    ((x + y) % 256) as u8,
                ])
            }));
            for image in [page, colour] {
                assert_eq!(
                    uneven_lighting(&image, &analysis(&image)),
                    lit_unevenly(&reduced(&image, LIGHTING_TILES)),
                    "{width}x{height}"
                );
            }
        }
    }

    #[test]
    fn keeps_an_evenly_lit_page_as_it_is() {
        let page = rows(800, 400, &[(50, 10), (90, 10), (130, 10)]);
        assert_eq!(normalise_background(page.gray().into_owned()), *page.gray());
    }

    #[test]
    fn thresholds_as_otsu() {
        let mut histogram = [0u64; 256];
        histogram[20] = 50;
        histogram[200] = 50;
        assert_eq!(otsu_threshold(&histogram), 21);
    }

    #[test]
    fn scales_with_keys_kernel() {
        let image = GrayImage::from_pixel(4, 4, Luma([100]));
        let scaled = scale(&Bitmap::Gray(image), 2.5);
        assert_eq!(scaled.dimensions(), (10, 10));
        assert!(scaled.pixels().all(|pixel| pixel.0[0] == 100));
    }

    /// A white page with dark rows from each `(top, height)` across its width.
    fn rows(width: u32, height: u32, inked: &[(u32, u32)]) -> Bitmap {
        let blocks: Vec<_> = inked
            .iter()
            .map(|&(top, rows)| (100, top, width - 200, rows))
            .collect();
        blocks_on(width, height, &blocks)
    }

    /// A white page with each dark `(left, top, width, height)` block.
    fn blocks_on(width: u32, height: u32, blocks: &[(u32, u32, u32, u32)]) -> Bitmap {
        let mut image = GrayImage::from_pixel(width, height, Luma([WHITE]));
        for &(left, top, columns, rows) in blocks {
            for y in top..top + rows {
                for x in left..left + columns {
                    image.put_pixel(x, y, Luma([0]));
                }
            }
        }
        Bitmap::Gray(image)
    }

    #[test]
    fn enlarges_lines_of_small_text() {
        let lines: Vec<(u32, u32)> = (0..20).map(|line| (50 + line * 16, 10)).collect();
        let factor = scale_factor(&rows(800, 400, &lines), 60_000_000, true);
        assert!((factor - 3.2).abs() < 1e-9, "{factor}");
    }

    /// A page set solid reads as two runs of hundreds of rows, and the specks above it, each about
    /// as wide as it is high, as the shortest (#199).
    #[test]
    fn keeps_solid_text_beside_specks() {
        let inked = [
            (300, 60, 5, 4),
            (900, 90, 6, 5),
            (500, 130, 9, 7),
            (1200, 170, 8, 9),
            (100, 300, 1400, 900),
            (100, 1250, 1400, 1000),
        ];
        assert_eq!(
            scale_factor(&blocks_on(1600, 2400, &inked), 60_000_000, true),
            1.0
        );
    }

    /// Lines of small text above and beside photos, as in a screenshot of a file browser, are
    /// enlarged, though the photos' rows outnumber theirs (#306).
    #[test]
    fn enlarges_small_text_beside_photos() {
        let mut inked: Vec<_> = (0..4).map(|line| (20, 20 + line * 24, 600, 12)).collect();
        for row in 0..3 {
            let top = 140 + row * 250;
            inked.push((20, top, 120, 12));
            inked.extend((0..4).map(|photo| (200 + photo * 270, top, 240, 220)));
        }
        let factor = scale_factor(&blocks_on(1314, 908, &inked), 60_000_000, true);
        assert!(factor > 2.0, "{factor}");
    }

    #[test]
    fn finds_the_skew_of_lines() {
        let mut image = GrayImage::from_pixel(800, 600, Luma([WHITE]));
        for line in 0..12 {
            for x in 50..750u32 {
                let y = 40 + line * 45 + (f64::from(x) * 3f64.to_radians().tan()) as u32;
                for thickness in 0..4 {
                    image.put_pixel(x, y + thickness, Luma([0]));
                }
            }
        }
        let image = Bitmap::Gray(image);
        let skew = skew_degrees(&analysis(&image));
        assert!((skew - 3.0).abs() < 0.2, "{skew}");
        let level = image.rotated(skew);
        assert!(skew_degrees(&analysis(&level)).abs() < MIN_CORRECTION_DEGREES);
    }

    /// A page of lines of text whose slope at each column is `slope_degrees(x)`.
    fn page_of_lines(slope_degrees: impl Fn(f64) -> f64) -> GrayImage {
        let mut image = GrayImage::from_pixel(1000, 800, Luma([WHITE]));
        for line in 0..14 {
            let mut y = 80.0 + f64::from(line) * 45.0;
            for x in 50..950u32 {
                y += slope_degrees(f64::from(x)).to_radians().tan();
                if x % 12 < 9 {
                    for thickness in 0..6 {
                        image.put_pixel(x, y as u32 + thickness, Luma([0]));
                    }
                }
            }
        }
        image
    }

    #[test]
    fn finds_lines_bending_across_a_curled_page_and_hardly_across_a_skewed_one() {
        let skewed = page_of_lines(|_| -3.0);
        let curl = curl_degrees(&analysis(&Bitmap::Gray(skewed)));
        assert!(curl < 4.0 * FINE_STEP_DEGREES, "{curl}");
        let curled = page_of_lines(|x| -8.0 * (1.0 - x / 1000.0));
        let curl = curl_degrees(&analysis(&Bitmap::Gray(curled)));
        assert!((4.0..8.0).contains(&curl), "{curl}");
    }

    fn sharpness_of_float_points(
        points: &[(f64, f64)],
        degrees: f64,
        diagonal: i64,
        rows: &mut [u64],
    ) -> f64 {
        let (sin, cos) = degrees.to_radians().sin_cos();
        rows.fill(0);
        for &(x, y) in points {
            let row = (y * cos - x * sin).round() as i64 + diagonal;
            rows[row as usize] += 1;
        }
        rows.iter()
            .map(|&count| (count as f64) * (count as f64))
            .sum()
    }

    #[test]
    fn projects_points_as_float_points_do() {
        let sizes = [(1, 1), (1, 9), (9, 1), (7, 5), (64, 48), (301, 97)];
        let mut angles = vec![0.0, -MAX_SKEW_DEGREES, MAX_SKEW_DEGREES, 45.0, -90.0, 0.05];
        let mut angle = -MAX_SKEW_DEGREES;
        while angle <= MAX_SKEW_DEGREES {
            angles.push(angle);
            angle += FINE_STEP_DEGREES * 3.0;
        }
        let mut projected = 0;
        for (width, height) in sizes {
            let image = GrayImage::from_fn(width, height, |x, y| {
                let dark = (x * 7 + y * 13) % 5 == 0 || (y * 3 + x) % 11 == 0;
                Luma([if dark { 0 } else { WHITE }])
            });
            let Some(mut projection) = Projection::of(&image, 1, 0..width) else {
                continue;
            };
            let (width, height) = (i64::from(width), i64::from(height));
            let points: Vec<(f64, f64)> = image
                .as_raw()
                .iter()
                .enumerate()
                .filter(|(_, &level)| level == 0)
                .map(|(index, _)| ((index as i64 % width) as f64, (index as i64 / width) as f64))
                .collect();
            assert_eq!(points.len(), projection.points.len());
            let diagonal = (width as f64).hypot(height as f64).ceil() as i64;
            assert_eq!(projection.diagonal, diagonal);
            let mut rows = vec![0u64; (2 * diagonal + 1) as usize];
            for &degrees in &angles {
                let expected = sharpness_of_float_points(&points, degrees, diagonal, &mut rows);
                let found = projection.sharpness(degrees);
                assert_eq!(
                    found.to_bits(),
                    expected.to_bits(),
                    "{width}x{height} {degrees}"
                );
                projected += 1;
            }
        }
        assert!(projected >= 3 * angles.len(), "{projected}");
    }
}
