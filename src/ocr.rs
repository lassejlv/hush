//! Local OCR (ocrs, pure Rust) and the sensitive spans it finds.

use std::ops::Range;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use ocrs::{ImageSource, OcrEngine, OcrEngineParams, OcrInput, TextItem};
use rten::Model;
use rten_imageproc::{
    PointF, RetrievalMode, RotatedRect, find_contours, min_area_rect, simplify_polygon,
};
use rten_tensor::prelude::*;
use rten_tensor::{NdTensor, NdTensorView};

use crate::redact::{Picture, Rect};
use crate::scan::{Kind, scan};

static DETECTION: &[u8] = include_bytes!("../models/text-detection.onnx");
static RECOGNITION: &[u8] = include_bytes!("../models/text-recognition.onnx");

/// The detection model's fixed input (width, height). ocrs squashes a larger picture into it,
/// which loses small text in a big screenshot, so larger pictures are detected tile by tile.
const TILE: (u32, u32) = (600, 800);
/// Tiles overlap by this much and their text masks are merged, so a word crossing a seam is
/// seen whole by at least one side of it.
const OVERLAP: u32 = 96;
/// Pictures with a longer side than this try detection at half size first.
const HALVE_ABOVE: u32 = 2000;
/// Median word height, in full-size pixels, at which the half-size pass is trusted.
const LARGE_TEXT: f32 = 20.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    pub kind: Kind,
    pub text: String,
    pub rect: Rect,
}

pub struct Scanner {
    engine: OcrEngine,
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl Scanner {
    pub fn load() -> Result<Self, String> {
        let model = |bytes| Model::load_static_slice(bytes).map_err(err);
        let engine = OcrEngine::new(OcrEngineParams {
            detection_model: Some(model(DETECTION)?),
            recognition_model: Some(model(RECOGNITION)?),
            ..Default::default()
        })
        .map_err(err)?;
        Ok(Scanner { engine })
    }

    /// Every sensitive span in the picture, as a padded box in image pixels.
    pub fn find(&self, pic: &Picture) -> Result<Vec<Finding>, String> {
        let input = self.prepare(&pic.rgba, pic.w, pic.h)?;
        let words = self.words(pic)?;
        let lines = self.engine.find_text_lines(&input, &words);
        let texts = self.engine.recognize_text(&input, &lines).map_err(err)?;
        let mut lines: Vec<Vec<(char, Rect)>> = texts
            .into_iter()
            .flatten()
            .map(|line| {
                let chars = line.chars().iter();
                chars
                    .map(|c| {
                        (
                            c.char,
                            Rect::new(
                                c.rect.left() as f32,
                                c.rect.top() as f32,
                                c.rect.width() as f32,
                                c.rect.height() as f32,
                            ),
                        )
                    })
                    .collect()
            })
            .collect();
        join_split_lines(&mut lines);
        let mut found = Vec::new();
        for chars in lines {
            let mut text = String::new();
            let mut starts = Vec::with_capacity(chars.len());
            for (c, _) in &chars {
                starts.push(text.len());
                text.push(*c);
            }
            let line_h = bounds(&chars).h;
            for hit in scan(&text) {
                let rect = chars
                    .iter()
                    .zip(&starts)
                    .filter(|&(&(c, _), &at)| hit.range.contains(&at) && c != ' ')
                    .map(|(&(_, r), _)| r)
                    .reduce(Rect::union);
                let Some(rect) = rect else { continue };
                let rect = rect
                    .pad(line_h * 0.2, line_h * 0.18)
                    .clamp(pic.w as f32, pic.h as f32);
                found.push(Finding {
                    kind: hit.kind,
                    text: text[hit.range].to_string(),
                    rect,
                });
            }
            if std::env::var_os("HUSH_OCR_DEBUG").is_some() {
                eprintln!("ocr: {text}");
            }
        }
        Ok(found)
    }

    fn prepare(&self, rgba: &[u8], w: u32, h: u32) -> Result<OcrInput, String> {
        self.engine
            .prepare_input(ImageSource::from_bytes(rgba, (w, h)).map_err(err)?)
            .map_err(err)
    }

    /// Word boxes in image pixels. A big picture is usually a HiDPI screenshot whose text is
    /// large, so it is looked at in half size first (a quarter of the work); when the words found
    /// there turn out small, it is looked at again in full.
    fn words(&self, pic: &Picture) -> Result<Vec<RotatedRect>, String> {
        if pic.w.max(pic.h) > HALVE_ABOVE {
            let words: Vec<RotatedRect> = self.detect(&half(pic))?.iter().map(doubled).collect();
            let mut heights: Vec<f32> = words.iter().map(|r| r.width().min(r.height())).collect();
            heights.sort_by(f32::total_cmp);
            if heights
                .get(heights.len() / 2)
                .is_some_and(|&h| h >= LARGE_TEXT)
            {
                return Ok(words);
            }
        }
        self.detect(pic)
    }

    /// Word boxes in one pass when the picture fits the model, else from a text mask stitched
    /// together from full-resolution tiles, so words crossing tiles stay whole.
    fn detect(&self, pic: &Picture) -> Result<Vec<RotatedRect>, String> {
        if pic.w <= TILE.0 && pic.h <= TILE.1 {
            return self
                .engine
                .detect_words(&self.prepare(&pic.rgba, pic.w, pic.h)?)
                .map_err(err);
        }
        let threshold = self.engine.detection_threshold();
        let tiles: Vec<_> = spans(pic.h, TILE.1)
            .into_iter()
            .flat_map(|tile_y| {
                spans(pic.w, TILE.0)
                    .into_iter()
                    .map(move |tile_x| (tile_x, tile_y.clone()))
            })
            .filter(|(tile_x, tile_y)| has_contrast(pic, tile_x, tile_y))
            .collect();
        let mask = Mutex::new(NdTensor::full([pic.h as usize, pic.w as usize], false));
        let next = AtomicUsize::new(0);
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4));
        std::thread::scope(|scope| {
            let workers: Vec<_> = (0..threads)
                .map(|_| {
                    scope.spawn(|| -> Result<(), String> {
                        while let Some((tile_x, tile_y)) =
                            tiles.get(next.fetch_add(1, Ordering::Relaxed))
                        {
                            let (tw, th) = (tile_x.len(), tile_y.len());
                            let mut tile = Vec::with_capacity(tw * th * 4);
                            for y in tile_y.clone() {
                                let row = (y * pic.w as usize + tile_x.start) * 4;
                                tile.extend_from_slice(&pic.rgba[row..row + tw * 4]);
                            }
                            let input = self.prepare(&tile, tw as u32, th as u32)?;
                            let score = self.engine.detect_text_pixels(&input).map_err(err)?;
                            let mut mask = mask.lock().expect("text mask");
                            for y in tile_y.clone() {
                                for x in tile_x.clone() {
                                    if score[[y - tile_y.start, x - tile_x.start]] > threshold {
                                        mask[[y, x]] = true;
                                    }
                                }
                            }
                        }
                        Ok(())
                    })
                })
                .collect();
            workers
                .into_iter()
                .try_for_each(|w| w.join().expect("a detection thread"))
        })?;
        Ok(word_boxes(mask.into_inner().expect("text mask").view()))
    }
}

fn bounds(chars: &[(char, Rect)]) -> Rect {
    chars
        .iter()
        .map(|c| c.1)
        .reduce(Rect::union)
        .expect("recognised lines hold characters")
}

/// OCR sometimes breaks one row of text in two, mid-word, where a word crosses a tile seam.
/// Rejoin pieces that sit end to end on the same row, so a split email or key is found and
/// hidden whole instead of half.
fn join_split_lines(lines: &mut Vec<Vec<(char, Rect)>>) {
    let follows = |a: Rect, b: Rect| {
        let h = a.h.min(b.h);
        let gap = b.x - a.right();
        let shared = a.bottom().min(b.bottom()) - a.y.max(b.y);
        gap > -0.5 * h && gap < 0.6 * h && shared > 0.6 * h
    };
    'scan: loop {
        for i in 0..lines.len() {
            for j in 0..lines.len() {
                let (a, b) = (bounds(&lines[i]), bounds(&lines[j]));
                if i == j || !follows(a, b) {
                    continue;
                }
                let tail = lines.remove(j);
                let i = if j < i { i - 1 } else { i };
                if b.x - a.right() > 0.25 * a.h.min(b.h) {
                    lines[i].push((' ', Rect::new(a.right(), a.y, b.x - a.right(), a.h)));
                }
                lines[i].extend(
                    tail.into_iter()
                        .filter(|(_, r)| r.x + r.w / 2.0 > a.right()),
                );
                continue 'scan;
            }
        }
        break;
    }
}

/// The picture at half size, each pixel the mean of four.
fn half(pic: &Picture) -> Picture {
    let (w, h) = (pic.w / 2, pic.h / 2);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            for c in 0..4 {
                let at = |dx: u32, dy: u32| {
                    pic.rgba[(((2 * y + dy) * pic.w + 2 * x + dx) * 4 + c) as usize] as u32
                };
                rgba.push(((at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1) + 2) / 4) as u8);
            }
        }
    }
    Picture::new(w, h, rgba)
}

fn doubled(r: &RotatedRect) -> RotatedRect {
    let c = r.center();
    RotatedRect::new(
        PointF::from_yx(c.y * 2.0, c.x * 2.0),
        r.up_axis(),
        r.width() * 2.0,
        r.height() * 2.0,
    )
}

/// Whether a tile holds anything that could be text: some spread of brightness. Blank margins and
/// flat panels, most of a typical screenshot, skip the model entirely.
fn has_contrast(pic: &Picture, xs: &Range<usize>, ys: &Range<usize>) -> bool {
    let (mut lo, mut hi) = (u8::MAX, u8::MIN);
    for y in ys.clone().step_by(2) {
        for x in xs.clone().step_by(2) {
            let i = (y * pic.w as usize + x) * 4;
            let px = &pic.rgba[i..i + 3];
            let luma = ((px[0] as u32 * 54 + px[1] as u32 * 183 + px[2] as u32 * 19) >> 8) as u8;
            lo = lo.min(luma);
            hi = hi.max(luma);
        }
    }
    hi - lo >= 24
}

/// Model-sized tiles along an axis of `len` pixels, spread evenly so each is whole and
/// neighbours overlap by at least `OVERLAP`.
fn spans(len: u32, tile: u32) -> Vec<Range<usize>> {
    let (len, tile, overlap) = (len as usize, tile as usize, OVERLAP as usize);
    if len <= tile {
        return (0..1).map(|_| 0..len).collect();
    }
    let n = (len - overlap).div_ceil(tile - overlap);
    (0..n)
        .map(|i| (len - tile) * i / (n - 1))
        .map(|s| s..s + tile)
        .collect()
}

/// The oriented boxes of the mask's connected blobs, grown by 3 px, as ocrs makes them.
fn word_boxes(mask: NdTensorView<bool, 2>) -> Vec<RotatedRect> {
    find_contours(mask, RetrievalMode::External)
        .iter()
        .filter_map(|poly| {
            let points: Vec<_> = poly.iter().map(|p| p.to_f32()).collect();
            min_area_rect(&simplify_polygon(&points, 2.0)).map(|mut r| {
                r.resize(r.width() + 6.0, r.height() + 6.0);
                r
            })
        })
        .filter(|r| r.area() >= 100.0)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, x: f32, y: f32) -> Vec<(char, Rect)> {
        text.chars()
            .enumerate()
            .map(|(i, c)| (c, Rect::new(x + i as f32 * 10.0, y, 9.0, 20.0)))
            .collect()
    }

    fn texts(lines: &[Vec<(char, Rect)>]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.iter().map(|c| c.0).collect())
            .collect()
    }

    #[test]
    fn a_row_split_mid_word_is_joined_back() {
        let mut lines = vec![
            line("ng@acme.io", 100.0, 0.0),
            line("To: billi", 10.0, 1.0),
            line("Next row", 10.0, 30.0),
        ];
        join_split_lines(&mut lines);
        assert_eq!(texts(&lines), ["To: billing@acme.io", "Next row"]);
        let mut overlapping = vec![
            line("lasse@vestergaard.", 0.0, 0.0),
            line(".dk>", 170.0, 0.0),
        ];
        join_split_lines(&mut overlapping);
        assert_eq!(
            texts(&overlapping),
            ["lasse@vestergaard.dk>"],
            "a character both pieces read is kept once"
        );
    }

    #[test]
    fn far_apart_text_on_one_row_stays_apart() {
        let mut lines = vec![line("Name", 0.0, 0.0), line("Total", 300.0, 0.0)];
        join_split_lines(&mut lines);
        assert_eq!(texts(&lines), ["Name", "Total"]);
    }

    #[test]
    fn tiles_cover_the_axis_overlap_and_stay_model_sized() {
        for len in [300u32, 600, 601, 1120, 3440, 5160] {
            let tiles = spans(len, 600);
            assert_eq!(tiles[0].start, 0);
            assert_eq!(tiles.last().map(|t| t.end), Some(len as usize));
            assert!(tiles.iter().all(|t| t.len() <= 600), "len {len}");
            for pair in tiles.windows(2) {
                assert!(
                    pair[0].end >= pair[1].start + OVERLAP as usize,
                    "len {len}: {pair:?}"
                );
            }
        }
    }
}
