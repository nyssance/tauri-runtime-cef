use cef::{
  BrowserHost, CefString, CompositionUnderline, ImplBrowserHost, KeyEventType, MouseButtonType,
  MouseEvent, Range, sys::cef_event_flags_t as Flag,
};
use std::time::Instant;
use windows::Win32::UI::{
  Input::KeyboardAndMouse::*,
  WindowsAndMessaging::{GetSystemMetrics, SM_CXDOUBLECLK, SM_CYDOUBLECLK},
};
use winit::{
  dpi::{LogicalPosition, LogicalSize, PhysicalPosition},
  event::{ElementState, Ime, MouseButton, MouseScrollDelta, WindowEvent},
  platform::scancode::PhysicalKeyExtScancode,
  window::{ImeCapabilities, ImeEnableRequest, ImeRequest, ImeRequestData, Window},
};

use super::Surface;

#[derive(Default)]
pub(super) struct Pointer {
  position: (i32, i32),
  last: Option<(Instant, MouseButton, (i32, i32))>,
  count: i32,
  buttons: u32,
}

fn modifiers() -> u32 {
  let mut flags = 0;
  for (key, mask, flag) in [
    (VK_SHIFT, i16::MIN, Flag::CEF_EVENTFLAG_SHIFT_DOWN),
    (VK_CONTROL, i16::MIN, Flag::CEF_EVENTFLAG_CONTROL_DOWN),
    (VK_MENU, i16::MIN, Flag::CEF_EVENTFLAG_ALT_DOWN),
    (VK_CAPITAL, 1, Flag::CEF_EVENTFLAG_CAPS_LOCK_ON),
    (VK_NUMLOCK, 1, Flag::CEF_EVENTFLAG_NUM_LOCK_ON),
  ] {
    if unsafe { GetKeyState(key.0.into()) } & mask != 0 {
      flags |= flag.0;
    }
  }
  flags as u32
}

fn logical(pos: PhysicalPosition<f64>, scale: f64) -> (i32, i32) {
  let pos = pos.to_logical::<i32>(scale);
  (pos.x, pos.y)
}

impl Pointer {
  fn event(&self) -> MouseEvent {
    MouseEvent {
      x: self.position.0,
      y: self.position.1,
      modifiers: modifiers() | self.buttons,
    }
  }

  fn click(&mut self, button: MouseButton, down: bool, mask: u32, scale: f64) {
    if down {
      let now = Instant::now();
      let again = self.last.is_some_and(|(time, previous, (x, y))| {
        button == previous
          && now.duration_since(time).as_millis() <= unsafe { GetDoubleClickTime() } as u128
          && 2.0 * self.position.0.abs_diff(x) as f64 * scale
            <= unsafe { GetSystemMetrics(SM_CXDOUBLECLK) } as f64
          && 2.0 * self.position.1.abs_diff(y) as f64 * scale
            <= unsafe { GetSystemMetrics(SM_CYDOUBLECLK) } as f64
      });
      self.count = if again { self.count + 1 } else { 1 };
      self.last = Some((now, button, self.position));
      self.buttons |= mask;
    } else {
      self.buttons &= !mask;
    }
  }
}

fn send_key(host: &BrowserHost, event: &winit::event::KeyEvent) {
  let Some(scan) = event.physical_key.to_scancode() else {
    return;
  };
  let vk = unsafe { MapVirtualKeyW(scan, MAPVK_VSC_TO_VK) };
  let up = event.state == ElementState::Released;
  let mut flags = modifiers();
  if event.repeat {
    flags |= Flag::CEF_EVENTFLAG_IS_REPEAT.0 as u32;
  }
  let system = flags & Flag::CEF_EVENTFLAG_ALT_DOWN.0 as u32 != 0;
  let mut key = cef::KeyEvent {
    type_: if up {
      KeyEventType::KEYUP
    } else {
      KeyEventType::RAWKEYDOWN
    },
    windows_key_code: vk as i32,
    native_key_code: (1
      | ((scan & 255) << 16)
      | (u32::from(scan > 255) << 24)
      | (u32::from(system) << 29)
      | (u32::from(up || event.repeat) << 30)
      | (u32::from(up) << 31)) as i32,
    is_system_key: system.into(),
    modifiers: flags,
    ..Default::default()
  };
  host.send_key_event(Some(&key));
  if !up
    && let Some(text) = event
      .text_with_all_modifiers
      .as_ref()
      .or(event.text.as_ref())
  {
    key.type_ = KeyEventType::CHAR;
    for unit in text.encode_utf16() {
      key.windows_key_code = unit.into();
      key.character = unit;
      key.unmodified_character = unit;
      host.send_key_event(Some(&key));
    }
  }
}

pub(super) fn ime_cursor(window: &dyn Window, pos: LogicalPosition<i32>, size: LogicalSize<i32>) {
  let data = ImeRequestData::default().with_cursor_area(pos.into(), size.into());
  let request = if window.ime_capabilities().is_none() {
    ImeRequest::Enable(
      ImeEnableRequest::new(ImeCapabilities::new().with_cursor_area(), data)
        .expect("IME cursor capability and area must match"),
    )
  } else {
    ImeRequest::Update(data)
  };
  if let Err(error) = window.request_ime_update(request) {
    log::warn!("cannot position IME: {error:?}");
  }
}

fn utf16_index(text: &str, offset: usize) -> u32 {
  text[..text.floor_char_boundary(offset.min(text.len()))]
    .encode_utf16()
    .count() as u32
}

fn ime(host: &BrowserHost, event: &Ime) {
  let invalid = Range {
    from: u32::MAX,
    to: u32::MAX,
  };
  match event {
    Ime::Commit(text) => {
      host.ime_commit_text(Some(&CefString::from(text.as_str())), Some(&invalid), 0)
    }
    Ime::Preedit(text, cursor) if !text.is_empty() => {
      let (start, end) = cursor.unwrap_or((text.len(), text.len()));
      let selection = Range {
        from: utf16_index(text, start),
        to: utf16_index(text, end),
      };
      let underline = CompositionUnderline {
        range: Range {
          from: 0,
          to: text.encode_utf16().count() as u32,
        },
        color: 0xff000000,
        ..Default::default()
      };
      host.ime_set_composition(
        Some(&CefString::from(text.as_str())),
        Some(&[underline]),
        Some(&invalid),
        Some(&selection),
      );
    }
    Ime::Preedit(..) | Ime::Disabled => host.ime_cancel_composition(),
    _ => {}
  }
}

impl Surface {
  pub(super) fn pointer_event(&self) -> MouseEvent {
    self.input.lock().expect("transparent pointer").event()
  }

  pub(crate) fn dispatch(&self, host: &BrowserHost, window: &dyn Window, event: &WindowEvent) {
    match event {
      WindowEvent::PointerMoved {
        position,
        primary: true,
        ..
      } => {
        self.input.lock().expect("transparent pointer").position =
          logical(*position, window.scale_factor());
        host.send_mouse_move_event(Some(&self.pointer_event()), 0);
      }
      WindowEvent::PointerLeft { primary: true, .. } => {
        host.send_mouse_move_event(Some(&self.pointer_event()), 1);
      }
      WindowEvent::PointerButton {
        position,
        primary: true,
        state,
        button,
        ..
      } => {
        let Some(button) = button.clone().mouse_button() else {
          return;
        };
        let (kind, flag) = match button {
          MouseButton::Left => (MouseButtonType::LEFT, Flag::CEF_EVENTFLAG_LEFT_MOUSE_BUTTON),
          MouseButton::Right => (
            MouseButtonType::RIGHT,
            Flag::CEF_EVENTFLAG_RIGHT_MOUSE_BUTTON,
          ),
          MouseButton::Middle => (
            MouseButtonType::MIDDLE,
            Flag::CEF_EVENTFLAG_MIDDLE_MOUSE_BUTTON,
          ),
          _ => return,
        };
        let down = *state == ElementState::Pressed;
        let scale = window.scale_factor();
        let (mouse, count) = {
          let mut pointer = self.input.lock().expect("transparent pointer");
          pointer.position = logical(*position, scale);
          pointer.click(button, down, flag.0 as u32, scale);
          (pointer.event(), pointer.count.max(1))
        };
        if down {
          host.set_focus(1);
        }
        host.send_mouse_click_event(Some(&mouse), kind, (!down).into(), count);
      }
      WindowEvent::MouseWheel { delta, .. } => {
        let mut mouse = self.pointer_event();
        let (dx, dy) = match delta {
          MouseScrollDelta::LineDelta(x, y) => {
            ((x * 120.).round() as i32, (y * 120.).round() as i32)
          }
          MouseScrollDelta::PixelDelta(p) => {
            mouse.modifiers |= Flag::CEF_EVENTFLAG_PRECISION_SCROLLING_DELTA.0 as u32;
            logical(*p, window.scale_factor())
          }
          _ => return,
        };
        host.send_mouse_wheel_event(Some(&mouse), dx, dy);
      }
      WindowEvent::Focused(focus) => {
        if *focus {
          ime_cursor(window, LogicalPosition::new(0, 0), LogicalSize::new(1, 1));
        } else {
          *self.input.lock().expect("transparent pointer") = Pointer::default();
          host.send_capture_lost_event();
          host.ime_cancel_composition();
        }
        host.set_focus((*focus).into());
      }
      WindowEvent::KeyboardInput {
        event,
        is_synthetic: false,
        ..
      } => send_key(host, event),
      WindowEvent::Ime(event) => ime(host, event),
      _ => {}
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn translates_physical_points_and_utf8_offsets_once() {
    for scale in [1.0, 1.25, 1.5, 2.0, 1.0] {
      let point = PhysicalPosition::new(100. * scale, 52. * scale);
      assert_eq!(logical(point, scale), (100, 52));
    }
    let text = "a中😀";
    assert_eq!(utf16_index(text, 4), 2);
    assert_eq!(utf16_index(text, text.len()), 4);
  }
}
