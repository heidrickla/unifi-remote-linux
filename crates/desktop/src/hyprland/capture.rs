//! One outstanding request per output. Copy the first picture even if nothing moves.

use super::{State, error, output::turned};
use crate::Msg;
use crate::capture::{Capture, Newest};
use crate::monitors::Shot;
use gstreamer as gst;
use rustix::fs::{MemfdFlags, memfd_create};
use std::fs::File;
use std::os::{fd::AsFd, unix::fs::FileExt};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_output::{Transform, WlOutput},
    wl_shm::{Format, WlShm},
    wl_shm_pool::WlShmPool,
};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{Event, Flags, ZwlrScreencopyFrameV1 as Frame},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1 as Manager,
};

delegate_noop!(State: ignore WlShm);
delegate_noop!(State: ignore WlShmPool);
delegate_noop!(State: ignore WlBuffer);
delegate_noop!(State: ignore Manager);

pub struct Screen {
    manager: Manager,
    shm: WlShm,
    parts: Vec<Part>,
    caps: gst::Caps,
    size: (usize, usize),
    newest: Newest,
    number: u64,
}

struct Part {
    output: WlOutput,
    transform: Transform,
    size: (usize, usize),
    frame: Option<Frame>,
    buffer: Option<Buffer>,
    inverted: bool,
    first: bool,
    last: Option<gst::Buffer>,
}

struct Buffer {
    wl: WlBuffer,
    file: File,
    stride: usize,
    format: Format,
    len: usize,
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.wl.destroy();
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        if let Some(frame) = self.frame.take() {
            frame.destroy();
        }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // Hyprland destroys outstanding frames with the manager.
        self.parts.clear();
        self.manager.destroy();
    }
}

impl Screen {
    pub fn new(s: &State, shot: &Shot) -> Result<Self, String> {
        let manager = s.globals.bind(&s.qh, 3..=3, ()).map_err(error)?;
        let shm = s.shm.clone();
        let mut parts = Vec::new();
        for part in &shot.parts {
            let output = s
                .outputs
                .values()
                .find(|o| o.name == part.connector)
                .ok_or("output disappeared")?;
            parts.push(Part {
                output: output.wl.clone(),
                transform: output.transform,
                size: (part.pixels.0 as usize, part.pixels.1 as usize),
                frame: None,
                buffer: None,
                inverted: false,
                first: true,
                last: None,
            });
        }
        let width = parts.iter().map(|p| p.size.0).sum::<usize>();
        let height = parts.iter().map(|p| p.size.1).max().ok_or("no outputs")?;
        if width.saturating_mul(height) > 64 * 1024 * 1024 {
            return Err("desktop picture too large".into());
        }
        let caps = gst::Caps::builder("video/x-raw")
            .field("format", "BGRx")
            .field("width", width as i32)
            .field("height", height as i32)
            .build();
        Ok(Self {
            manager,
            shm,
            parts,
            caps,
            size: (width, height),
            newest: Newest::default(),
            number: 0,
        })
    }

    pub fn uses(&self, output: &WlOutput) -> bool {
        self.parts.iter().any(|part| &part.output == output)
    }

    pub fn start(&mut self, number: u64, qh: &QueueHandle<State>) -> Capture {
        self.number = number;
        for (i, part) in self.parts.iter_mut().enumerate() {
            part.frame = Some(self.manager.capture_output(1, &part.output, qh, i));
        }
        Capture::wayland(self.newest.clone())
    }

    fn handle(
        &mut self,
        frame: &Frame,
        event: Event,
        index: usize,
        qh: &QueueHandle<State>,
    ) -> Result<Option<gst::Sample>, String> {
        let Some(part) = self
            .parts
            .get_mut(index)
            .filter(|p| p.frame.as_ref() == Some(frame))
        else {
            return Ok(None);
        };
        match event {
            Event::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                let WEnum::Value(format) = format else {
                    return Err("unknown shared memory format".into());
                };
                let (w, h) = (width as usize, height as usize);
                let size = if turned(part.transform) {
                    (h, w)
                } else {
                    (w, h)
                };
                if size != part.size {
                    return Err("output changed size".into());
                }
                if part
                    .buffer
                    .as_ref()
                    .is_none_or(|b| b.format != format || b.stride != stride as usize)
                {
                    part.buffer = Some(Buffer::new(&self.shm, qh, format, width, height, stride)?);
                }
            }
            Event::BufferDone => {
                let buffer = part.buffer.as_ref().ok_or("no shared memory format")?;
                if part.first {
                    frame.copy(&buffer.wl);
                } else {
                    frame.copy_with_damage(&buffer.wl);
                }
            }
            Event::Flags {
                flags: WEnum::Value(flags),
            } => part.inverted = flags.contains(Flags::YInvert),
            Event::Failed => return Err("Hyprland could not copy the output".into()),
            Event::Ready { .. } => {
                let buffer = part.buffer.as_ref().ok_or("no screen buffer")?;
                let pixels = buffer.picture(part.size, part.transform, part.inverted)?;
                frame.destroy();
                part.first = false;
                part.inverted = false;
                part.frame = Some(self.manager.capture_output(1, &part.output, qh, index));
                let picture = if self.parts.len() == 1 {
                    pixels
                } else {
                    self.parts[index].last = Some(pixels);
                    if self.parts.iter().any(|p| p.last.is_none()) {
                        return Ok(None);
                    }
                    self.join()?
                };
                return Ok(Some(
                    gst::Sample::builder()
                        .caps(&self.caps)
                        .buffer(&picture)
                        .build(),
                ));
            }
            _ => {}
        }
        Ok(None)
    }

    fn join(&self) -> Result<gst::Buffer, String> {
        let (width, height) = self.size;
        let mut pixels = vec![0; width * height * 4];
        let mut start = 0;
        for part in &self.parts {
            let src = part
                .last
                .as_ref()
                .ok_or("missing picture")?
                .map_readable()
                .map_err(error)?;
            let row = part.size.0 * 4;
            for (dest, source) in pixels
                .chunks_exact_mut(width * 4)
                .zip(src.chunks_exact(row))
            {
                dest[start..start + row].copy_from_slice(source);
            }
            start += row;
        }
        Ok(gst::Buffer::from_slice(pixels))
    }
}

impl Dispatch<Frame, usize> for State {
    fn event(
        s: &mut Self,
        frame: &Frame,
        event: Event,
        index: &usize,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let Some(screen) = &mut s.capture else { return };
        match screen.handle(frame, event, *index, qh) {
            Ok(Some(sample)) => screen.newest.put(sample, &s.to, screen.number),
            Ok(None) => {}
            Err(message) => {
                let _ = s.to.send(Msg::CaptureFailed {
                    number: screen.number,
                    message,
                });
                s.capture = None;
            }
        }
    }
}

impl Buffer {
    fn new(
        shm: &WlShm,
        qh: &QueueHandle<State>,
        format: Format,
        width: u32,
        height: u32,
        stride: u32,
    ) -> Result<Self, String> {
        use Format::*;
        if !matches!(
            format,
            Argb8888
                | Xrgb8888
                | Abgr8888
                | Xbgr8888
                | Argb2101010
                | Xrgb2101010
                | Abgr2101010
                | Xbgr2101010
        ) {
            return Err(format!("unsupported screen format {format:?}"));
        }
        let len = stride
            .checked_mul(height)
            .filter(|n| *n > 0 && *n <= 256 * 1024 * 1024 && stride >= width * 4)
            .ok_or("invalid screen stride")?;
        let file = File::from(memfd_create("screen", MemfdFlags::CLOEXEC).map_err(error)?);
        file.set_len(u64::from(len)).map_err(error)?;
        let pool = shm.create_pool(file.as_fd(), len as i32, qh, ());
        let wl = pool.create_buffer(
            0,
            width as i32,
            height as i32,
            stride as i32,
            format,
            qh,
            (),
        );
        pool.destroy();
        Ok(Self {
            wl,
            file,
            stride: stride as usize,
            format,
            len: len as usize,
        })
    }

    fn picture(
        &self,
        (width, height): (usize, usize),
        transform: Transform,
        inverted: bool,
    ) -> Result<gst::Buffer, String> {
        let mut raw = gst::Buffer::with_size(self.len).map_err(error)?;
        {
            let mut bytes = raw.make_mut().map_writable().map_err(error)?;
            self.file.read_exact_at(&mut bytes, 0).map_err(error)?;
            let row = if turned(transform) { height } else { width };
            for line in bytes.chunks_exact_mut(self.stride) {
                bgrx(&mut line[..row * 4], self.format);
            }
            if transform != Transform::Normal || inverted || self.stride != width * 4 {
                return Ok(gst::Buffer::from_slice(upright(
                    &bytes,
                    row,
                    self.stride,
                    transform,
                    inverted,
                )));
            }
        }
        Ok(raw)
    }
}

fn bgrx(line: &mut [u8], format: Format) {
    use Format::*;
    match format {
        Argb8888 | Xrgb8888 => {}
        Abgr8888 | Xbgr8888 => {
            for pixel in line.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
        }
        _ => {
            let swap = matches!(format, Abgr2101010 | Xbgr2101010);
            for pixel in line.as_chunks_mut::<4>().0 {
                let n = u32::from_le_bytes(*pixel);
                let (lo, green, hi) = ((n >> 2) as u8, (n >> 12) as u8, (n >> 22) as u8);
                *pixel = if swap {
                    [hi, green, lo, 255]
                } else {
                    [lo, green, hi, 255]
                };
            }
        }
    }
}

fn upright(
    bytes: &[u8],
    width: usize,
    stride: usize,
    transform: Transform,
    inverted: bool,
) -> Vec<u8> {
    let height = bytes.len() / stride;
    let columns = if turned(transform) { height } else { width };
    let mut out = vec![0; width * height * 4];
    for (y, row) in bytes.chunks_exact(stride).enumerate() {
        let y = if inverted { height - 1 - y } else { y };
        for (x, pixel) in row[..width * 4].as_chunks::<4>().0.iter().enumerate() {
            let (u, v) = match transform {
                Transform::_90 => (height - 1 - y, x),
                Transform::_180 => (width - 1 - x, height - 1 - y),
                Transform::_270 => (y, width - 1 - x),
                Transform::Flipped => (width - 1 - x, y),
                Transform::Flipped90 => (y, x),
                Transform::Flipped180 => (x, height - 1 - y),
                Transform::Flipped270 => (height - 1 - y, width - 1 - x),
                _ => (x, y),
            };
            let at = (v * columns + u) * 4;
            out[at..at + 4].copy_from_slice(pixel);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_and_ten_bit_channels_become_bgr() {
        let mut line = [1, 2, 3, 4, 5, 6, 7, 8];
        bgrx(&mut line, Format::Abgr8888);
        assert_eq!(line, [3, 2, 1, 4, 7, 6, 5, 8]);
        let packed = ((1023u32 << 20) | (512 << 10) | 4).to_le_bytes();
        for (format, expected) in [
            (Format::Xrgb2101010, [1, 128, 255, 255]),
            (Format::Xbgr2101010, [255, 128, 1, 255]),
        ] {
            let mut pixel = packed;
            bgrx(&mut pixel, format);
            assert_eq!(pixel, expected);
        }
    }

    #[test]
    fn padding_flip_and_rotation_are_independent() {
        let src = [1, 2, 3, 0, 4, 5, 6, 0].map(|n| [n; 4]).concat();
        let read = |t, i| {
            upright(&src, 3, 16, t, i)
                .into_iter()
                .step_by(4)
                .collect::<Vec<_>>()
        };
        assert_eq!(read(Transform::Normal, true), [4, 5, 6, 1, 2, 3]);
        for (transform, expected) in [
            (Transform::Normal, [1, 2, 3, 4, 5, 6]),
            (Transform::_90, [4, 1, 5, 2, 6, 3]),
            (Transform::_180, [6, 5, 4, 3, 2, 1]),
            (Transform::_270, [3, 6, 2, 5, 1, 4]),
            (Transform::Flipped, [3, 2, 1, 6, 5, 4]),
            (Transform::Flipped90, [1, 4, 2, 5, 3, 6]),
            (Transform::Flipped180, [4, 5, 6, 1, 2, 3]),
            (Transform::Flipped270, [6, 3, 5, 2, 4, 1]),
        ] {
            assert_eq!(read(transform, false), expected, "{transform:?}");
        }
        assert_eq!(read(Transform::Flipped270, true), [3, 6, 2, 5, 1, 4]);
    }
}
