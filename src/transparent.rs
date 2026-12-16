//! Windows composition for dedicated, single-webview hosts.
mod input;

use std::sync::{Arc, Mutex};

use crate::{Offscreen, OffscreenView};
use cef::{rc::*, *};
use winit::{
  cursor::CursorIcon,
  dpi::{LogicalPosition, LogicalSize},
  window::Window,
};

pub(crate) fn selected(
  labels: &[&str],
  window: &str,
  view: &str,
  transparent: bool,
  externally_managed: bool,
) -> bool {
  transparent && !externally_managed && window == view && labels.contains(&view)
}

pub(crate) fn renderer(window: &Arc<dyn Window>) -> Offscreen {
  let mut options = Offscreen::new(AlphaRenderer::new);
  let weak = Arc::downgrade(window);
  options.cursor_handler = Some(Arc::new(move |kind, _| {
    let Some(window) = weak.upgrade() else { return };
    let icon = match kind {
      CursorType::HAND => CursorIcon::Pointer,
      CursorType::IBEAM => CursorIcon::Text,
      CursorType::GRAB => CursorIcon::Grab,
      CursorType::GRABBING => CursorIcon::Grabbing,
      CursorType::MOVE => CursorIcon::Move,
      CursorType::EASTWESTRESIZE => CursorIcon::EwResize,
      CursorType::NORTHSOUTHRESIZE => CursorIcon::NsResize,
      CursorType::CROSS => CursorIcon::Crosshair,
      CursorType::WAIT => CursorIcon::Wait,
      CursorType::NOTALLOWED => CursorIcon::NotAllowed,
      _ => CursorIcon::Default,
    };
    window.set_cursor(icon.into());
  }));
  options
}

#[derive(Default)]
pub(crate) struct Surface {
  frames: Mutex<Frames>,
  input: Mutex<input::Pointer>,
}

#[derive(Default)]
struct Frames {
  view: Frame,
  popup: Frame,
  popup_origin: (i32, i32),
}

#[derive(Default)]
struct Frame {
  size: (usize, usize),
  pixels: Vec<u32>,
}

impl Frame {
  fn update(&mut self, bytes: &[u8], size: (usize, usize)) {
    self.size = size;
    self.pixels.resize(size.0 * size.1, 0);
    // Both CEF BGRA and the Windows 32-bit DIB are little endian. Keep premultiplied alpha.
    // SAFETY: u32 has no padding or invalid bit patterns. Expose only the initialized
    // portion of this exclusively borrowed buffer, never the uninitialized capacity.
    let len = std::mem::size_of_val(self.pixels.as_slice());
    let output =
      unsafe { std::slice::from_raw_parts_mut(self.pixels.as_mut_ptr().cast::<u8>(), len) };
    output.copy_from_slice(bytes);
  }

  fn overlay(&self, target: &mut [u32], width: usize, (x, y): (i32, i32)) {
    if self.pixels.is_empty() {
      return;
    }
    for (row, pixels) in self.pixels.chunks_exact(self.size.0).enumerate() {
      let dy = y as i64 + row as i64;
      if !(0..(target.len() / width) as i64).contains(&dy) {
        continue;
      }
      let dest = &mut target[dy as usize * width..][..width];
      for (dst, &src) in dest
        .iter_mut()
        .skip(x.max(0) as usize)
        .zip(pixels.iter().skip(x.saturating_neg().max(0) as usize))
      {
        let weight = 255 - (src >> 24);
        let channel = |shift: u32| {
          let below = (*dst >> shift) & 255;
          let above = (src >> shift) & 255;
          (above + (below * weight + 127) / 255).min(255) << shift
        };
        *dst = channel(0) | channel(8) | channel(16) | channel(24);
      }
    }
  }
}

impl Surface {
  pub(crate) fn draw(&self, output: &mut [u32], width: u32, height: u32) {
    let frames = self.frames.lock().expect("transparent frames");
    if frames.view.size != (width as usize, height as usize) {
      output.fill(0);
      return;
    }
    output.copy_from_slice(&frames.view.pixels);
    frames
      .popup
      .overlay(output, width as usize, frames.popup_origin);
  }
}

// Desktop origins are already physical and may be negative on secondary monitors.
fn screen_point(origin: (i32, i32), view: (i32, i32), scale: f64) -> (i32, i32) {
  let point = LogicalPosition::new(view.0, view.1).to_physical::<i32>(scale);
  (origin.0 + point.x, origin.1 + point.y)
}

wrap_render_handler! {
  struct AlphaRenderer {
    view: OffscreenView,
  }

  impl RenderHandler {
    fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
      if let Some(rect) = rect {
        // OffscreenView already stores logical coordinates.
        let bounds = self.view.bounds().size.to_logical::<i32>(1.0);
        *rect = Rect { x: 0, y: 0, width: bounds.width.max(1), height: bounds.height.max(1) };
      }
    }

    fn screen_info(&self, _browser: Option<&mut Browser>, info: Option<&mut ScreenInfo>) -> i32 {
      let (Some(info), Some(window)) = (info, self.view.window()) else { return 0 };
      info.device_scale_factor = window.scale_factor() as f32;
      1
    }

    fn screen_point(
      &self, _browser: Option<&mut Browser>, x: i32, y: i32, sx: Option<&mut i32>, sy: Option<&mut i32>,
    ) -> i32 {
      let (Some(sx), Some(sy), Some(window)) = (sx, sy, self.view.window()) else { return 0 };
      let Ok(origin) = window.outer_position() else { return 0 };
      let offset = window.surface_position();
      (*sx, *sy) = screen_point((origin.x + offset.x, origin.y + offset.y), (x, y), window.scale_factor());
      1
    }

    fn on_popup_show(&self, _browser: Option<&mut Browser>, show: i32) {
      if show == 0 && let Some(surface) = &self.view.transparent {
        surface.frames.lock().expect("transparent frames").popup = Frame::default();
        self.view.request_redraw();
      }
    }

    fn on_popup_size(&self, _browser: Option<&mut Browser>, rect: Option<&Rect>) {
      let (Some(surface), Some(rect), Some(window)) =
        (&self.view.transparent, rect, self.view.window()) else { return };
      let pos = LogicalPosition::new(rect.x, rect.y).to_physical::<i32>(window.scale_factor());
      surface.frames.lock().expect("transparent frames").popup_origin = (pos.x, pos.y);
      self.view.request_redraw();
    }

    fn on_ime_composition_range_changed(
      &self, _browser: Option<&mut Browser>, _range: Option<&Range>, bounds: Option<&[Rect]>,
    ) {
      if let (Some(window), Some(rect)) = (self.view.window(), bounds.and_then(|v| v.last())) {
        input::ime_cursor(&*window, LogicalPosition::new(rect.x, rect.y),
          LogicalSize::new(rect.width.max(1), rect.height.max(1)));
      }
    }

    fn on_paint(
      &self, _browser: Option<&mut Browser>, kind: PaintElementType,
      _dirty: Option<&[Rect]>, buffer: *const u8, width: i32, height: i32,
    ) {
      let Some(surface) = &self.view.transparent else { return };
      if buffer.is_null() || width <= 0 || height <= 0 { return; }
      let size = (width as usize, height as usize);
      let Some(len) = size.0.checked_mul(size.1).and_then(|n| n.checked_mul(4))
        .filter(|&n| n <= isize::MAX as usize) else { return };
      // SAFETY: CEF owns width * height BGRA pixels until this callback returns.
      let bytes = unsafe { std::slice::from_raw_parts(buffer, len) };
      {
        let mut frames = surface.frames.lock().expect("transparent frames");
        match kind {
          PaintElementType::VIEW => frames.view.update(bytes, size),
          PaintElementType::POPUP => frames.popup.update(bytes, size),
          _ => return,
        }
      }
      self.view.request_redraw();
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn only_the_requested_top_level_view_owns_the_surface() {
    let labels = ["aux"];
    assert!(selected(&labels, "aux", "aux", true, false));
    assert!(!selected(&labels, "main", "main", true, false));
    assert!(!selected(&labels, "main", "aux", true, false));
    assert!(!selected(&labels, "aux", "aux", false, false));
    assert!(!selected(&labels, "aux", "aux", true, true));
  }

  #[test]
  fn scales_view_offsets_without_rescaling_desktop_origins() {
    let mut surface = Surface::default();
    for (scale, origin, expected) in [
      (1., (100, 200), (200, 252)),
      (1.25, (-1920, 0), (-1795, 65)),
      (1.5, (0, -1080), (150, -1002)),
      (2., (1920, 0), (2120, 104)),
      (1., (100, 200), (200, 252)),
    ] {
      assert_eq!(screen_point(origin, (100, 52), scale), expected);
      let side = (200. * scale) as usize;
      let mut output = vec![u32::MAX; side * side];
      surface
        .frames
        .get_mut()
        .unwrap()
        .view
        .update(&vec![0; side * side * 4], (side, side));
      surface.draw(&mut output, side as u32, side as u32);
      assert!(output.iter().all(|pixel| *pixel == 0));
    }
  }

  #[test]
  fn keeps_alpha_clips_popup_and_clears_mismatched_frames() {
    let mut surface = Surface::default();
    let frames = surface.frames.get_mut().unwrap();
    frames
      .view
      .update(&[0, 0, 0, 0, 0, 0, 128, 128, 255, 0, 0, 255], (3, 1));
    let mut dst = [0; 3];
    surface.draw(&mut dst, 3, 1);
    assert_eq!(dst, [0, 0x80800000, 0xff0000ff]);
    let frames = surface.frames.get_mut().unwrap();
    frames.popup_origin = (-1, 0);
    frames
      .popup
      .update(&[0, 0, 0, 255, 0, 0, 255, 255, 0, 128, 0, 128], (3, 1));
    surface.draw(&mut dst, 3, 1);
    assert_eq!(dst, [0xffff0000, 0xc0408000, 0xff0000ff]);
    surface.draw(&mut dst, 1, 3);
    assert_eq!(dst, [0; 3]);
  }
}
