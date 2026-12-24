//! The present-stage framebuffer and PNG output.
//!
//! Pixels are packed `0x00RRGGBB` and row-major. Keeping this separate from
//! PPU memory makes a PNG dump an exact stand-in for what the window shows.

use std::path::Path;

/// Default width; the actual frame width is whatever `width` says.
pub const WIDTH: usize = 160;
pub const HEIGHT: usize = 144;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// 0x00RRGGBB per pixel, row-major, `width` pixels per row.
    pub pixels: Vec<u32>,
    pub width: usize,
    /// Rows; defaults to the Game Boy's 144, the GBA's 160 otherwise.
    pub height: usize,
    pub number: u64,
}

impl Frame {
    pub fn new(number: u64) -> Self {
        Self { pixels: vec![0; WIDTH * HEIGHT], width: WIDTH, height: HEIGHT, number }
    }

    /// Build a frame from packed pixels of the given width and height.
    pub fn from_pixels(pixels: Vec<u32>, width: usize, number: u64) -> Self {
        let height = pixels.len().checked_div(width).unwrap_or(0);
        Self { pixels, width, height, number }
    }

    /// A frame with an explicit height (the GBA's 240x160).
    pub fn sized(pixels: Vec<u32>, width: usize, height: usize, number: u64) -> Self {
        Self { pixels, width, height, number }
    }

    /// RGB8 bytes, row-major (what PNG wants).
    pub fn rgb8(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels.len() * 3);
        for &p in &self.pixels {
            out.push((p >> 16) as u8);
            out.push((p >> 8) as u8);
            out.push(p as u8);
        }
        out
    }

    /// Write the frame as an RGB PNG (optionally integer-upscaled for viewing).
    pub fn write_png(&self, path: impl AsRef<Path>, scale: usize) -> Result<(), String> {
        let path = path.as_ref();
        let scale = scale.clamp(1, 8);
        let fw = self.width;
        let fh = self.height;
        let (w, h) = (fw * scale, fh * scale);
        let mut rgb = Vec::with_capacity(w * h * 3);
        for y in 0..fh {
            for _ in 0..scale {
                for x in 0..fw {
                    let p = self.pixels[y * fw + x];
                    let b = [(p >> 16) as u8, (p >> 8) as u8, p as u8];
                    for _ in 0..scale {
                        rgb.extend_from_slice(&b);
                    }
                }
            }
        }
        let file = std::fs::File::create(path)
            .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
        let mut encoder = png::Encoder::new(file, w as u32, h as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("cannot write PNG header: {e}"))?;
        writer
            .write_image_data(&rgb)
            .map_err(|e| format!("cannot write PNG pixels: {e}"))?;
        Ok(())
    }

    /// [`Frame::write_png`], upscaled through a picture filter.
    pub fn write_filtered_png(&self, path: impl AsRef<Path>, scale: usize, filter: crate::video::Filter) -> Result<(), String> {
        let path = path.as_ref();
        if filter == crate::video::Filter::Nearest {
            return self.write_png(path, scale);
        }
        let scale = scale.clamp(1, 8);
        let height = self.pixels.len() / self.width;
        let mut scaler = crate::video::Scaler::new(filter);
        let out = scaler.run(&self.pixels, self.width, height, scale);
        let bytes: Vec<u8> = out.iter().flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8]).collect();
        let w = self.width * scale;
        let h = height * scale;
        let file = std::fs::File::create(path)
            .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
        let mut encoder = png::Encoder::new(file, w as u32, h as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("cannot write PNG header: {e}"))?;
        writer
            .write_image_data(&bytes)
            .map_err(|e| format!("cannot write PNG pixels: {e}"))?;
        Ok(())
    }
}

/// Write an RGB8 picture as a PNG, upscaled `scale` times through `filter`.
pub fn write_scaled_png(
    path: impl AsRef<Path>,
    rgb8: &[u8],
    filter: crate::video::Filter,
    scale: usize,
    width: usize,
    height: usize,
) -> Result<(), String> {
    let path = path.as_ref();
    let mut packed = vec![0; width * height];
    crate::video::pack_rgb8(rgb8, &mut packed);
    let mut scaler = crate::video::Scaler::new(filter);
    let out = scaler.run(&packed, width, height, scale);
    let bytes: Vec<u8> = out.iter().flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8]).collect();
    let file = std::fs::File::create(path)
        .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    let mut encoder = png::Encoder::new(file, (width * scale) as u32, (height * scale) as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|e| format!("cannot write PNG header: {e}"))?;
        writer
            .write_image_data(&bytes)
            .map_err(|e| format!("cannot write PNG pixels: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_round_trip_size() {
        let mut f = Frame::new(1);
        f.pixels.fill(0x00_00_ff);
        let path = std::env::temp_dir().join(format!("ezgb-test-{}.png", std::process::id()));
        assert!(f.write_png(&path, 1).is_ok());
        let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&path).unwrap()));
        let mut reader = dec.read_info().unwrap();
        let info = reader.info();
        assert_eq!((info.width, info.height), (WIDTH as u32, HEIGHT as u32));
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut buf).unwrap();
        let mut px = vec![0u32; WIDTH * HEIGHT];
        crate::video::pack_rgb8(&buf, &mut px);
        assert_eq!(px, vec![0x00_00_ff; WIDTH * HEIGHT]);
        std::fs::remove_file(path).ok();
    }
}
