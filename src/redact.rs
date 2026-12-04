//! Rectangles in image pixels and the three ways to hide what's under them.

use std::sync::Arc;

/// An RGBA picture, straight-alpha sRGB, rows top to bottom.
#[derive(Clone)]
pub struct Picture {
    pub w: u32,
    pub h: u32,
    pub rgba: Arc<[u8]>,
}

impl Picture {
    pub fn new(w: u32, h: u32, rgba: Vec<u8>) -> Self {
        assert_eq!(
            rgba.len(),
            (w * h * 4) as usize,
            "rgba length must match the size"
        );
        Picture {
            w,
            h,
            rgba: rgba.into(),
        }
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let img = image::load_from_memory(bytes)
            .map_err(|e| e.to_string())?
            .into_rgba8();
        let (w, h) = img.dimensions();
        Ok(Picture::new(w, h, img.into_raw()))
    }

    pub fn png(&self) -> Vec<u8> {
        let mut out = Vec::new();
        image::write_buffer_with_format(
            &mut std::io::Cursor::new(&mut out),
            &self.rgba,
            self.w,
            self.h,
            image::ExtendedColorType::Rgba8,
            image::ImageFormat::Png,
        )
        .expect("PNG encoding into memory");
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Rect { x, y, w, h }
    }

    pub fn spanning(a: [f32; 2], b: [f32; 2]) -> Self {
        Rect::new(
            a[0].min(b[0]),
            a[1].min(b[1]),
            (a[0] - b[0]).abs(),
            (a[1] - b[1]).abs(),
        )
    }

    pub fn right(self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    pub fn union(self, o: Rect) -> Rect {
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        Rect::new(
            x,
            y,
            self.right().max(o.right()) - x,
            self.bottom().max(o.bottom()) - y,
        )
    }

    pub fn pad(self, dx: f32, dy: f32) -> Rect {
        Rect::new(
            self.x - dx,
            self.y - dy,
            self.w + 2.0 * dx,
            self.h + 2.0 * dy,
        )
    }

    pub fn clamp(self, w: f32, h: f32) -> Rect {
        let x = self.x.clamp(0.0, w);
        let y = self.y.clamp(0.0, h);
        Rect::new(
            x,
            y,
            self.right().clamp(0.0, w) - x,
            self.bottom().clamp(0.0, h) - y,
        )
    }

    /// The whole pixels this rect touches, inside a `w`×`h` picture.
    pub fn pixels(self, w: u32, h: u32) -> Option<(u32, u32, u32, u32)> {
        let x0 = self.x.floor().clamp(0.0, w as f32) as u32;
        let y0 = self.y.floor().clamp(0.0, h as f32) as u32;
        let x1 = self.right().ceil().clamp(0.0, w as f32) as u32;
        let y1 = self.bottom().ceil().clamp(0.0, h as f32) as u32;
        (x1 > x0 && y1 > y0).then_some((x0, y0, x1 - x0, y1 - y0))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Blur,
    Pixelate,
    Black,
}

impl Style {
    pub const ALL: [Style; 3] = [Style::Blur, Style::Pixelate, Style::Black];

    pub fn label(self) -> &'static str {
        match self {
            Style::Blur => "Blur",
            Style::Pixelate => "Pixelate",
            Style::Black => "Black",
        }
    }
}

/// Gaussian sigma in image pixels for a strength in 0..=1.
pub fn blur_sigma(strength: f32) -> f32 {
    2.0 + strength.clamp(0.0, 1.0) * 30.0
}

/// Mosaic block size in image pixels for a strength in 0..=1.
pub fn block_size(strength: f32) -> u32 {
    (4.0 + strength.clamp(0.0, 1.0) * 40.0).round() as u32
}

/// The hidden version of one region: an RGBA patch the size of `Rect::pixels`.
pub fn patch(src: &Picture, region: (u32, u32, u32, u32), style: Style, strength: f32) -> Vec<u8> {
    let (x0, y0, w, h) = region;
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in y0..y0 + h {
        let start = ((y * src.w + x0) * 4) as usize;
        out.extend_from_slice(&src.rgba[start..start + (w * 4) as usize]);
    }
    match style {
        Style::Black => {
            for px in out.as_chunks_mut::<4>().0 {
                *px = [0, 0, 0, 255];
            }
        }
        Style::Pixelate => mosaic(&mut out, w, h, block_size(strength)),
        Style::Blur => gaussian(&mut out, w, h, blur_sigma(strength)),
    }
    out
}

/// The picture with every region hidden, exactly as the editor previews it.
pub fn compose(src: &Picture, regions: &[Rect], style: Style, strength: f32) -> Picture {
    let mut out = src.rgba.to_vec();
    for r in regions {
        let Some(px) = r.pixels(src.w, src.h) else {
            continue;
        };
        let (x0, y0, w, h) = px;
        let p = patch(src, px, style, strength);
        for row in 0..h {
            let dst = (((y0 + row) * src.w + x0) * 4) as usize;
            let from = (row * w * 4) as usize;
            out[dst..dst + (w * 4) as usize].copy_from_slice(&p[from..from + (w * 4) as usize]);
        }
    }
    Picture::new(src.w, src.h, out)
}

fn mosaic(buf: &mut [u8], w: u32, h: u32, block: u32) {
    let block = block.max(1);
    for by in (0..h).step_by(block as usize) {
        for bx in (0..w).step_by(block as usize) {
            let (bw, bh) = (block.min(w - bx), block.min(h - by));
            let mut sum = [0u64; 4];
            for y in by..by + bh {
                for x in bx..bx + bw {
                    let i = ((y * w + x) * 4) as usize;
                    for c in 0..4 {
                        sum[c] += buf[i + c] as u64;
                    }
                }
            }
            let n = (bw * bh) as u64;
            let avg = sum.map(|s| ((s + n / 2) / n) as u8);
            for y in by..by + bh {
                for x in bx..bx + bw {
                    let i = ((y * w + x) * 4) as usize;
                    buf[i..i + 4].copy_from_slice(&avg);
                }
            }
        }
    }
}

/// Three box passes per axis approximate a Gaussian (Kovesi), edges clamped to the region so
/// nothing outside it bleeds in.
fn gaussian(buf: &mut [u8], w: u32, h: u32, sigma: f32) {
    let (w, h) = (w as usize, h as usize);
    let mut a: Vec<f32> = buf.iter().map(|&v| v as f32).collect();
    let mut b = vec![0.0f32; a.len()];
    for r in box_radii(sigma) {
        box_pass(&a, &mut b, w, h, r, true);
        box_pass(&b, &mut a, w, h, r, false);
    }
    for (o, v) in buf.iter_mut().zip(a) {
        *o = v.round().clamp(0.0, 255.0) as u8;
    }
}

fn box_radii(sigma: f32) -> [usize; 3] {
    let n = 3.0f32;
    let ideal = (12.0 * sigma * sigma / n + 1.0).sqrt();
    let mut wl = ideal.floor() as i32;
    if wl % 2 == 0 {
        wl -= 1;
    }
    let wu = wl + 2;
    let wlf = wl as f32;
    let m = ((12.0 * sigma * sigma - n * wlf * wlf - 4.0 * n * wlf - 3.0 * n) / (-4.0 * wlf - 4.0))
        .round() as i32;
    std::array::from_fn(|i| (((if (i as i32) < m { wl } else { wu }) - 1) / 2).max(0) as usize)
}

fn box_pass(src: &[f32], dst: &mut [f32], w: usize, h: usize, r: usize, horizontal: bool) {
    let (len, lines) = if horizontal { (w, h) } else { (h, w) };
    let idx = |line: usize, i: usize| {
        if horizontal {
            (line * w + i) * 4
        } else {
            (i * w + line) * 4
        }
    };
    let norm = 1.0 / (2 * r + 1) as f32;
    for line in 0..lines {
        for c in 0..4 {
            let at = |i: isize| src[idx(line, i.clamp(0, len as isize - 1) as usize) + c];
            let mut acc: f32 = (-(r as isize)..=r as isize).map(at).sum();
            for i in 0..len {
                dst[idx(line, i) + c] = acc * norm;
                acc += at(i as isize + r as isize + 1) - at(i as isize - r as isize);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stripes(w: u32, h: u32) -> Picture {
        let mut rgba = Vec::new();
        for _y in 0..h {
            for x in 0..w {
                let v = if x % 2 == 0 { 255 } else { 0 };
                rgba.extend_from_slice(&[v, v, v, 255]);
            }
        }
        Picture::new(w, h, rgba)
    }

    #[test]
    fn black_covers_every_pixel() {
        let pic = stripes(10, 6);
        let p = patch(&pic, (2, 1, 5, 3), Style::Black, 0.5);
        assert_eq!(p.len(), 5 * 3 * 4);
        assert!(p.chunks(4).all(|px| px == [0, 0, 0, 255]));
    }

    #[test]
    fn blur_flattens_stripes() {
        let pic = stripes(80, 20);
        let p = patch(&pic, (0, 0, 80, 20), Style::Blur, 0.3);
        let middle = p
            .chunks(4)
            .enumerate()
            .filter(|(i, _)| (30..50).contains(&(i % 80)))
            .map(|(_, px)| px[0]);
        let spread = middle.fold((255u8, 0u8), |(lo, hi), v| (lo.min(v), hi.max(v)));
        assert!(
            spread.1 - spread.0 < 12,
            "stripes survived the blur: {spread:?}"
        );
    }

    #[test]
    fn mosaic_blocks_are_flat() {
        let pic = stripes(16, 16);
        let p = patch(&pic, (0, 0, 16, 16), Style::Pixelate, 0.0);
        let block = block_size(0.0) as usize;
        let first = &p[0..4];
        for y in 0..block {
            for x in 0..block {
                let i = (y * 16 + x) * 4;
                assert_eq!(&p[i..i + 4], first);
            }
        }
    }

    #[test]
    fn compose_leaves_outside_untouched() {
        let pic = stripes(20, 10);
        let out = compose(&pic, &[Rect::new(5.0, 2.0, 4.0, 4.0)], Style::Black, 1.0);
        assert_eq!(&out.rgba[0..4], &pic.rgba[0..4]);
        let inside = ((3 * 20 + 6) * 4) as usize;
        assert_eq!(&out.rgba[inside..inside + 4], &[0, 0, 0, 255]);
    }

    #[test]
    fn rect_pixels_round_outward_and_clip() {
        assert_eq!(
            Rect::new(1.4, 2.6, 3.0, 1.0).pixels(10, 10),
            Some((1, 2, 4, 2))
        );
        assert_eq!(
            Rect::new(-5.0, -5.0, 8.0, 8.0).pixels(10, 10),
            Some((0, 0, 3, 3))
        );
        assert_eq!(Rect::new(20.0, 0.0, 5.0, 5.0).pixels(10, 10), None);
    }
}
