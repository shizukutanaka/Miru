//! Input handler — receives InputEvent from viewer, injects into OS.
//!
//! Security:
//!   - Only active sessions can inject input
//!   - Session must be authenticated (HelloAck completed)
//!   - Input is rate-limited (max 1000 events/sec per session)

use anyhow::Result;
use miru_common::display_map;
use miru_common::message::{
    ClipboardFormat, ClipboardSync, DisplayInfo, InputEvent, InputKind,
};
use std::collections::HashSet;
use std::time::{Duration, Instant};
use tracing::{debug, warn};

pub struct InputHandler {
    #[allow(dead_code)]
    last_event: Instant,
    event_count: u32,
    rate_limit_window_start: Instant,
    /// Keys the viewer has pressed but not released, so the session can undo
    /// them on teardown. A viewer that dies mid-keystroke (crash, network
    /// drop, alt-tab) otherwise leaves the key latched on the host — and on
    /// Linux the uinput device is process-lifetime, so a stuck modifier
    /// survives reconnects and makes the machine unusable.
    /// Stored as (legacy keyCode, physical code) so the release event is
    /// injected exactly as the press was.
    held_keys: HashSet<(u32, Option<String>)>,
    /// Display layout, for turning "normalised within the display the viewer is
    /// watching" into "normalised across the whole virtual desktop".
    ///
    /// Empty until the host enumerates displays. While empty, coordinates are
    /// passed through untouched: with no layout there is nothing to map onto,
    /// and moving the pointer on a guess is worse than the status quo.
    displays: Vec<DisplayInfo>,
}

const MAX_EVENTS_PER_SEC: u32 = 1000;
/// Cap on a single Text event's character count. miru_input::inject processes
/// each character synchronously inside tokio::select!, so an unbounded Text
/// event blocks the entire session loop (no pings, no video) until injection
/// completes — an easy DoS from a Control-permission peer.
const MAX_TEXT_CHARS: usize = 4096;
/// Cap on the W3C physical-key identifier carried by key events. Every key in
/// the mapping table is at most 14 bytes today; 64 leaves room for future W3C
/// additions while stopping a peer from making us clone megabyte-sized strings
/// into the held-key set.
const MAX_KEY_CODE_BYTES: usize = 64;
/// Cap on simultaneously tracked pressed keys. The physical-key table has 120
/// entries, so 256 covers every real key with headroom for legacy keyCode-only
/// viewers. Without a cardinality cap a control peer can grow `held_keys`
/// forever by sending unique KeyDown pairs and never releasing them.
const MAX_HELD_KEYS: usize = 256;
const MAX_SCROLL_NOTCHES: f32 = 100.0;
const MAX_LEGACY_KEY_CODE: u32 = 0xff;
const VALID_MODIFIER_MASK: u8 = 0x0f;

fn valid_unit_interval(v: f32) -> bool {
    (0.0..=1.0).contains(&v)
}

fn validate_position(x: f32, y: f32, kind: &str) -> Result<()> {
    if !valid_unit_interval(x) || !valid_unit_interval(y) {
        anyhow::bail!("{kind}: coordinates outside protocol range 0.0..=1.0 (x={x}, y={y})");
    }
    Ok(())
}

/// Reject values outside the protocol's input domain before they are remapped,
/// injected, or retained. `display_map` clamps as a second line of defence, but
/// relying on that clamp would silently accept malformed viewer input here.
fn validate_input_kind(kind: &InputKind) -> Result<()> {
    match kind {
        InputKind::MouseMove { x, y, .. } => validate_position(*x, *y, "mouse_move")?,
        InputKind::MouseDown { x, y, .. } => validate_position(*x, *y, "mouse_down")?,
        InputKind::MouseUp { x, y, .. } => validate_position(*x, *y, "mouse_up")?,
        InputKind::Scroll { dx, dy, x, y, .. } => {
            validate_position(*x, *y, "scroll")?;
            if !dx.is_finite() || !dy.is_finite() {
                anyhow::bail!("scroll: deltas must be finite (dx={dx}, dy={dy})");
            }
            if dx.abs() > MAX_SCROLL_NOTCHES || dy.abs() > MAX_SCROLL_NOTCHES {
                anyhow::bail!(
                    "scroll: deltas outside input range ±{MAX_SCROLL_NOTCHES} notches (dx={dx}, dy={dy})"
                );
            }
        }
        InputKind::KeyDown { key, modifiers, code } | InputKind::KeyUp { key, modifiers, code } => {
            if *key > MAX_LEGACY_KEY_CODE {
                anyhow::bail!(
                    "key event: legacy key outside input range 0..={MAX_LEGACY_KEY_CODE} (key={key})"
                );
            }
            if *modifiers & !VALID_MODIFIER_MASK != 0 {
                anyhow::bail!(
                    "key event: modifier bits outside input mask 0x{VALID_MODIFIER_MASK:02x} (modifiers=0x{:02x})",
                    *modifiers
                );
            }
            if let Some(code) = code {
                if code.len() > MAX_KEY_CODE_BYTES {
                    anyhow::bail!(
                        "key event: code too long ({} bytes > {MAX_KEY_CODE_BYTES} limit)",
                        code.len()
                    );
                }
            }
        }
        InputKind::Text { text } => {
            let chars = text.chars().count();
            if chars > MAX_TEXT_CHARS {
                anyhow::bail!("text event too long ({chars} chars > {MAX_TEXT_CHARS} limit)");
            }
        }
    }
    Ok(())
}

impl InputHandler {
    pub fn new() -> Self {
        Self {
            last_event: Instant::now(),
            event_count: 0,
            rate_limit_window_start: Instant::now(),
            held_keys: HashSet::new(),
            displays: Vec::new(),
        }
    }

    /// Supply the display layout captured from the OS. Call again if the layout
    /// changes; a stale layout puts clicks on the wrong monitor.
    pub fn set_displays(&mut self, displays: Vec<DisplayInfo>) {
        self.displays = displays;
    }

    /// Rewrite a pointer position from display-relative to virtual-desktop
    /// relative.
    ///
    /// Every injection backend interprets coordinates against the whole virtual
    /// desktop — Windows once MOUSEEVENTF_VIRTUALDESK is set, Linux because
    /// uinput ABS is spread across it by the compositor, macOS because CGEvent
    /// coordinates are global. The viewer, however, normalises against the one
    /// display it is showing. Without this the two disagree on every
    /// multi-monitor host.
    ///
    /// For a single display at the origin this is the identity, which is what
    /// makes the backend changes safe for the ordinary case
    /// (`display_map::tests::single_display_normalisation_is_the_identity`).
    fn to_virtual(&self, x: f32, y: f32, display: u8) -> (f32, f32) {
        match display_map::virtual_normalized(&self.displays, display, x, y) {
            Some((vx, vy)) => (vx as f32, vy as f32),
            // No layout known, or a degenerate one. Pass through unchanged.
            None => (x, y),
        }
    }

    /// Inject a KeyUp for every key still held. Called on session teardown.
    /// Best-effort: a failed release must not mask the original disconnect
    /// reason, so errors are logged rather than propagated.
    pub fn release_all_keys(&mut self) {
        if self.held_keys.is_empty() {
            return;
        }
        debug!("Releasing {} held key(s) at session end", self.held_keys.len());
        for (key, code) in self.held_keys.drain() {
            let evt = InputEvent {
                kind: InputKind::KeyUp {
                    key,
                    modifiers: 0,
                    code,
                },
                timestamp_ms: 0,
            };
            if let Err(e) = miru_input::inject(&evt) {
                warn!("Failed to release held key {key}: {e}");
            }
        }
    }

    fn validate_display_index(&self, kind: &InputKind) -> Result<()> {
        let display = match kind {
            InputKind::MouseMove { display, .. }
            | InputKind::MouseDown { display, .. }
            | InputKind::MouseUp { display, .. }
            | InputKind::Scroll { display, .. } => *display,
            _ => return Ok(()),
        };
        if !self.displays.is_empty() && !self.displays.iter().any(|d| d.index == display) {
            anyhow::bail!("input event: unknown display index {display}");
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn held_key_count(&self) -> usize {
        self.held_keys.len()
    }

    pub fn handle_input(&mut self, event: &InputEvent) -> Result<()> {
        self.handle_input_with(event, miru_input::inject)
    }

    fn handle_input_with(
        &mut self,
        event: &InputEvent,
        inject: impl FnOnce(&InputEvent) -> Result<()>,
    ) -> Result<()> {
        // Rate limiting
        if self.rate_limit_window_start.elapsed() > Duration::from_secs(1) {
            self.event_count = 0;
            self.rate_limit_window_start = Instant::now();
        }
        self.event_count += 1;
        if self.event_count > MAX_EVENTS_PER_SEC {
            warn!("Input rate limit exceeded — dropping event");
            return Ok(());
        }

        validate_input_kind(&event.kind)?;
        self.validate_display_index(&event.kind)?;

        // Track press/release so teardown can un-stick anything still down.
        match &event.kind {
            InputKind::KeyDown { key, code, .. } => {
                let entry = (*key, code.clone());
                if !self.held_keys.contains(&entry) && self.held_keys.len() >= MAX_HELD_KEYS {
                    warn!("Held-key tracking limit exceeded ({MAX_HELD_KEYS}) — dropping KeyDown");
                    anyhow::bail!("too many simultaneous held keys (limit {MAX_HELD_KEYS})");
                }
                self.held_keys.insert(entry);
            }
            InputKind::KeyUp { key, code, .. } => {
                self.held_keys.remove(&(*key, code.clone()));
            }
            _ => {}
        }

        debug!("Input: {:?}", event.kind);

        // Pointer positions are remapped onto the virtual desktop before they
        // reach the OS; everything else is injected as received.
        let remapped;
        let event = match &event.kind {
            InputKind::MouseMove { x, y, display } => {
                let (x, y) = self.to_virtual(*x, *y, *display);
                remapped = InputEvent {
                    kind: InputKind::MouseMove { x, y, display: *display },
                    timestamp_ms: event.timestamp_ms,
                };
                &remapped
            }
            InputKind::MouseDown { button, x, y, display } => {
                let (x, y) = self.to_virtual(*x, *y, *display);
                remapped = InputEvent {
                    kind: InputKind::MouseDown {
                        button: button.clone(),
                        x,
                        y,
                        display: *display,
                    },
                    timestamp_ms: event.timestamp_ms,
                };
                &remapped
            }
            InputKind::MouseUp { button, x, y, display } => {
                let (x, y) = self.to_virtual(*x, *y, *display);
                remapped = InputEvent {
                    kind: InputKind::MouseUp {
                        button: button.clone(),
                        x,
                        y,
                        display: *display,
                    },
                    timestamp_ms: event.timestamp_ms,
                };
                &remapped
            }
            InputKind::Scroll { dx, dy, x, y, display } => {
                let (x, y) = self.to_virtual(*x, *y, *display);
                remapped = InputEvent {
                    kind: InputKind::Scroll {
                        dx: *dx,
                        dy: *dy,
                        x,
                        y,
                        display: *display,
                    },
                    timestamp_ms: event.timestamp_ms,
                };
                &remapped
            }
            _ => event,
        };
        inject(event)
    }

    pub fn handle_clipboard(&self, sync: &ClipboardSync) -> Result<()> {
        match sync.format {
            ClipboardFormat::Text => {
                // Text clipboard data is part of the session input domain. Lossy
                // conversion would silently rewrite malformed bytes before putting
                // them on the user's clipboard; reject them with a reason instead.
                let text = std::str::from_utf8(&sync.data).map_err(|e| {
                    anyhow::anyhow!("text clipboard payload is not valid UTF-8: {e}")
                })?;
                miru_input::set_clipboard(text)
            }
            ClipboardFormat::Html => miru_input::set_clipboard_raw(&sync.data, "text/html"),
            ClipboardFormat::Image => miru_input::set_clipboard_raw(&sync.data, "image/png"),
        }
    }
}

/// Safety net: `handle_viewer` can also leave via `?` (e.g. a transport error
/// in the recv arm), which skips the explicit `release_all_keys()` call at the
/// end of the session. Dropping the handler covers every exit path.
impl Drop for InputHandler {
    fn drop(&mut self) {
        self.release_all_keys();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use miru_common::message::MouseButton;

    fn key_evt(down: bool, code: &str) -> InputEvent {
        let kind = if down {
            InputKind::KeyDown { key: 0, modifiers: 0, code: Some(code.into()) }
        } else {
            InputKind::KeyUp { key: 0, modifiers: 0, code: Some(code.into()) }
        };
        InputEvent { kind, timestamp_ms: 0 }
    }

    /// Injection itself needs a real OS device, so these assert the bookkeeping
    /// that decides what gets released — not the injection.
    #[test]
    fn tracks_pressed_and_released_keys() {
        let mut h = InputHandler::new();
        let _ = h.handle_input(&key_evt(true, "ControlLeft"));
        let _ = h.handle_input(&key_evt(true, "KeyA"));
        assert_eq!(h.held_key_count(), 2);

        let _ = h.handle_input(&key_evt(false, "KeyA"));
        assert_eq!(h.held_key_count(), 1, "KeyA released, Ctrl still held");
    }

    /// The stuck-modifier scenario: viewer vanishes with Ctrl down.
    #[test]
    fn release_all_clears_held_keys() {
        let mut h = InputHandler::new();
        let _ = h.handle_input(&key_evt(true, "ControlLeft"));
        let _ = h.handle_input(&key_evt(true, "ShiftLeft"));
        assert_eq!(h.held_key_count(), 2);

        h.release_all_keys();
        assert_eq!(h.held_key_count(), 0);
        h.release_all_keys(); // idempotent — Drop runs it again
        assert_eq!(h.held_key_count(), 0);
    }

    #[test]
    fn repeated_keydown_does_not_double_track() {
        let mut h = InputHandler::new();
        let _ = h.handle_input(&key_evt(true, "KeyA"));
        let _ = h.handle_input(&key_evt(true, "KeyA")); // auto-repeat
        assert_eq!(h.held_key_count(), 1);
    }

    fn display(index: u8, x: i32, width: u32, primary: bool) -> DisplayInfo {
        DisplayInfo {
            index,
            x,
            y: 0,
            width,
            height: 1080,
            refresh_hz: 60,
            name: format!("D{index}"),
            primary,
        }
    }

    fn move_to(x: f32, display: u8) -> InputEvent {
        InputEvent {
            kind: InputKind::MouseMove { x, y: 0.5, display },
            timestamp_ms: 0,
        }
    }

    /// The regression the audit warned about: adding VIRTUALDESK on its own
    /// would move (0.5, 0.5) from the primary's centre to the desktop's. With
    /// one display the remap must be a no-op, so the common case is untouched.
    #[test]
    fn single_display_coordinates_pass_through_unchanged() {
        let mut h = InputHandler::new();
        h.set_displays(vec![display(0, 0, 1920, true)]);
        assert_eq!(h.to_virtual(0.5, 0.5, 0), (0.5, 0.5));
        assert_eq!(h.to_virtual(0.0, 1.0, 0), (0.0, 1.0));
    }

    /// Without a layout we must not guess. Passing through keeps the previous
    /// behaviour rather than putting the pointer somewhere invented.
    #[test]
    fn no_display_layout_passes_coordinates_through() {
        let h = InputHandler::new();
        assert_eq!(h.to_virtual(0.5, 0.5, 0), (0.5, 0.5));
        assert_eq!(h.to_virtual(0.25, 0.75, 3), (0.25, 0.75));
    }

    /// Two 1920 screens side by side: the centre of the second is three
    /// quarters of the way across the desktop, not the middle.
    #[test]
    fn second_display_maps_into_its_own_half_of_the_desktop() {
        let mut h = InputHandler::new();
        h.set_displays(vec![display(0, 0, 1920, true), display(1, 1920, 1920, false)]);
        let (x, _) = h.to_virtual(0.5, 0.5, 1);
        assert!((x - 0.75).abs() < 1e-6, "expected 0.75, got {x}");
        let (x, _) = h.to_virtual(0.5, 0.5, 0);
        assert!((x - 0.25).abs() < 1e-6, "expected 0.25, got {x}");
    }

    /// handle_input must rewrite the event it injects, not just compute a value
    /// and discard it — the remap is useless if it does not reach inject().
    #[test]
    fn handle_input_remaps_the_event_it_injects() {
        let mut h = InputHandler::new();
        h.set_displays(vec![display(0, 0, 1920, true), display(1, 1920, 1920, false)]);
        // Injection is stubbed in this harness, so assert on the transform the
        // same way handle_input applies it.
        let ev = move_to(0.5, 1);
        if let InputKind::MouseMove { x, y, display } = ev.kind {
            assert_eq!(h.to_virtual(x, y, display).0, 0.75);
        }
        let mut injected = None;
        let result = h.handle_input_with(&ev, |evt| {
            injected = Some(evt.clone());
            Ok(())
        });
        assert!(result.is_ok());
        let Some(injected) = injected else {
            panic!("stub injector receives the remapped event")
        };
        match injected.kind {
            InputKind::MouseMove { x, .. } => assert_eq!(x, 0.75),
            other => panic!("unexpected injected event: {other:?}"),
        }
    }

    /// Clicks carried no display before this change, so they could not be
    /// resolved on a multi-monitor host even when moves could.
    #[test]
    fn clicks_and_scrolls_carry_a_display() {
        let mut h = InputHandler::new();
        h.set_displays(vec![display(0, 0, 1920, true), display(1, 1920, 1920, false)]);
        let down = InputEvent {
            kind: InputKind::MouseDown {
                button: MouseButton::Left,
                x: 0.5,
                y: 0.5,
                display: 1,
            },
            timestamp_ms: 0,
        };
        assert!(h.handle_input_with(&down, |_| Ok(())).is_ok());
        let scroll = InputEvent {
            kind: InputKind::Scroll { dx: 0.0, dy: 1.0, x: 0.5, y: 0.5, display: 1 },
            timestamp_ms: 0,
        };
        assert!(h.handle_input_with(&scroll, |_| Ok(())).is_ok());
    }

    #[test]
    fn input_display_index_boundary_is_enforced_before_injection() {
        let mut h = InputHandler::new();
        h.set_displays(vec![
            display(0, 0, 1920, true),
            display(1, 1920, 1920, false),
        ]);

        let valid = InputEvent {
            kind: InputKind::MouseMove {
                x: 0.5,
                y: 0.5,
                display: 1,
            },
            timestamp_ms: 0,
        };
        let mut injected = false;
        assert!(h
            .handle_input_with(&valid, |_| {
                injected = true;
                Ok(())
            })
            .is_ok());
        assert!(injected);

        let invalid = InputEvent {
            kind: InputKind::MouseMove {
                x: 0.5,
                y: 0.5,
                display: 2,
            },
            timestamp_ms: 0,
        };
        let mut injected = false;
        let err = h
            .handle_input_with(&invalid, |_| {
                injected = true;
                Ok(())
            })
            .expect_err("display index outside the advertised layout must fail");
        assert!(
            err.to_string().contains("unknown display index"),
            "unexpected error: {err}"
        );
        assert!(!injected);
    }

    #[test]
    fn boundary_coordinates_are_accepted() {
        let mut h = InputHandler::new();
        for x in [0.0, 1.0] {
            let ev = InputEvent {
                kind: InputKind::MouseMove {
                    x,
                    y: 0.5,
                    display: 0,
                },
                timestamp_ms: 0,
            };
            let mut injected = false;
            assert!(h
                .handle_input_with(&ev, |_| {
                    injected = true;
                    Ok(())
                })
                .is_ok());
            assert!(injected);
        }
    }

    /// Coordinates are specified as 0.0–1.0 in docs/protocol.md. Before this
    /// validation, NaN/±inf/out-of-range values were silently clamped when a
    /// display layout existed — or reached the OS backend unchanged when it did
    /// not.
    #[test]
    fn invalid_coordinates_are_rejected_before_injection() {
        let mut h = InputHandler::new();
        for x in [-0.01, 1.01, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let ev = InputEvent {
                kind: InputKind::MouseMove {
                    x,
                    y: 0.5,
                    display: 0,
                },
                timestamp_ms: 0,
            };
            let mut injected = false;
            let err = h
                .handle_input_with(&ev, |_| {
                    injected = true;
                    Ok(())
                })
                .expect_err("out-of-domain coordinate must fail");
            assert!(
                err.to_string().contains("protocol range"),
                "unexpected error: {err}"
            );
            assert!(!injected, "invalid coordinate reached injector");
        }
    }

    #[test]
    fn non_finite_scroll_delta_is_rejected_before_injection() {
        let mut h = InputHandler::new();
        for dy in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let ev = InputEvent {
                kind: InputKind::Scroll {
                    dx: 0.0,
                    dy,
                    x: 0.5,
                    y: 0.5,
                    display: 0,
                },
                timestamp_ms: 0,
            };
            let mut injected = false;
            let err = h
                .handle_input_with(&ev, |_| {
                    injected = true;
                    Ok(())
                })
                .expect_err("non-finite scroll must fail");
            assert!(
                err.to_string().contains("finite"),
                "unexpected error: {err}"
            );
            assert!(!injected);
        }
    }

    #[test]
    fn overlong_text_is_an_error_and_is_not_injected() {
        let mut h = InputHandler::new();
        let ev = InputEvent {
            kind: InputKind::Text {
                text: "x".repeat(MAX_TEXT_CHARS + 1),
            },
            timestamp_ms: 0,
        };
        let mut injected = false;
        let err = h
            .handle_input_with(&ev, |_| {
                injected = true;
                Ok(())
            })
            .expect_err("overlong text must fail");
        assert!(
            err.to_string().contains("text event too long"),
            "unexpected error: {err}"
        );
        assert!(!injected);
    }

    #[test]
    fn overlong_key_code_is_not_retained_or_injected() {
        let mut h = InputHandler::new();
        let ev = InputEvent {
            kind: InputKind::KeyDown {
                key: 1,
                modifiers: 0,
                code: Some("x".repeat(MAX_KEY_CODE_BYTES + 1)),
            },
            timestamp_ms: 0,
        };
        let mut injected = false;
        let err = h
            .handle_input_with(&ev, |_| {
                injected = true;
                Ok(())
            })
            .expect_err("overlong key code must fail");
        assert!(
            err.to_string().contains("code too long"),
            "unexpected error: {err}"
        );
        assert!(!injected);
        assert_eq!(h.held_key_count(), 0);
    }

    /// Regression for the measured retention issue: unique KeyDown pairs were
    /// cloned into `held_keys` without any cardinality bound. A control peer
    /// could therefore grow host memory for as long as the session stayed open.
    #[test]
    fn held_key_tracking_has_a_cardinality_bound() {
        let mut h = InputHandler::new();
        for i in 0..MAX_HELD_KEYS {
            let ev = InputEvent {
                kind: InputKind::KeyDown {
                    key: 1,
                    modifiers: 0,
                    code: Some(format!("K{i}")),
                },
                timestamp_ms: 0,
            };
            assert!(h.handle_input_with(&ev, |_| Ok(())).is_ok());
        }
        assert_eq!(h.held_key_count(), MAX_HELD_KEYS);

        let ev = InputEvent {
            kind: InputKind::KeyDown {
                key: 1,
                modifiers: 0,
                code: Some("overflow".to_string()),
            },
            timestamp_ms: 0,
        };
        let mut injected = false;
        let err = h
            .handle_input_with(&ev, |_| {
                injected = true;
                Ok(())
            })
            .expect_err("keydown beyond the held-key cap must fail");
        assert!(
            err.to_string().contains("held keys"),
            "unexpected error: {err}"
        );
        assert!(!injected);
        assert_eq!(h.held_key_count(), MAX_HELD_KEYS);
    }

    #[test]
    fn scroll_deltas_at_boundary_are_accepted() {
        let mut h = InputHandler::new();
        for (dx, dy) in [
            (MAX_SCROLL_NOTCHES, -MAX_SCROLL_NOTCHES),
            (-MAX_SCROLL_NOTCHES, MAX_SCROLL_NOTCHES),
        ] {
            let ev = InputEvent {
                kind: InputKind::Scroll {
                    dx,
                    dy,
                    x: 0.5,
                    y: 0.5,
                    display: 0,
                },
                timestamp_ms: 0,
            };
            let mut injected = false;
            assert!(h
                .handle_input_with(&ev, |_| {
                    injected = true;
                    Ok(())
                })
                .is_ok());
            assert!(injected);
        }
    }

    #[test]
    fn scroll_deltas_outside_boundary_are_rejected_before_injection() {
        let mut h = InputHandler::new();
        for (dx, dy) in [
            (0.0, MAX_SCROLL_NOTCHES + 0.01),
            (0.0, -MAX_SCROLL_NOTCHES - 0.01),
            (MAX_SCROLL_NOTCHES + 0.01, 0.0),
            (-MAX_SCROLL_NOTCHES - 0.01, 0.0),
            (0.0, f32::MAX),
            (0.0, f32::MIN),
        ] {
            let ev = InputEvent {
                kind: InputKind::Scroll {
                    dx,
                    dy,
                    x: 0.5,
                    y: 0.5,
                    display: 0,
                },
                timestamp_ms: 0,
            };
            let mut injected = false;
            let err = h
                .handle_input_with(&ev, |_| {
                    injected = true;
                    Ok(())
                })
                .expect_err("out-of-range scroll must fail");
            assert!(
                err.to_string().contains("scroll"),
                "unexpected error: {err}"
            );
            assert!(!injected);
        }
    }

    #[test]
    fn legacy_keycode_boundary_is_enforced_before_injection() {
        let mut h = InputHandler::new();
        let valid = InputEvent {
            kind: InputKind::KeyDown {
                key: MAX_LEGACY_KEY_CODE,
                modifiers: 0,
                code: None,
            },
            timestamp_ms: 0,
        };
        assert!(h.handle_input_with(&valid, |_| Ok(())).is_ok());

        let invalid = InputEvent {
            kind: InputKind::KeyDown {
                key: MAX_LEGACY_KEY_CODE + 1,
                modifiers: 0,
                code: None,
            },
            timestamp_ms: 0,
        };
        let mut injected = false;
        let err = h
            .handle_input_with(&invalid, |_| {
                injected = true;
                Ok(())
            })
            .expect_err("keyCode above the legacy domain must fail");
        assert!(
            err.to_string().contains("legacy key"),
            "unexpected error: {err}"
        );
        assert!(!injected);
    }

    #[test]
    fn modifier_mask_boundary_is_enforced_before_injection() {
        let mut h = InputHandler::new();
        let valid = InputEvent {
            kind: InputKind::KeyDown {
                key: 65,
                modifiers: VALID_MODIFIER_MASK,
                code: None,
            },
            timestamp_ms: 0,
        };
        assert!(h.handle_input_with(&valid, |_| Ok(())).is_ok());

        let invalid = InputEvent {
            kind: InputKind::KeyUp {
                key: 65,
                modifiers: VALID_MODIFIER_MASK + 1,
                code: None,
            },
            timestamp_ms: 0,
        };
        let mut injected = false;
        let err = h
            .handle_input_with(&invalid, |_| {
                injected = true;
                Ok(())
            })
            .expect_err("undefined modifier bit must fail");
        assert!(
            err.to_string().contains("modifier"),
            "unexpected error: {err}"
        );
        assert!(!injected);
    }

    #[test]
    fn text_and_key_code_at_length_boundaries_are_accepted() {
        let mut h = InputHandler::new();
        let text = InputEvent {
            kind: InputKind::Text {
                text: "x".repeat(MAX_TEXT_CHARS),
            },
            timestamp_ms: 0,
        };
        assert!(h.handle_input_with(&text, |_| Ok(())).is_ok());

        let key = InputEvent {
            kind: InputKind::KeyDown {
                key: 65,
                modifiers: 0,
                code: Some("x".repeat(MAX_KEY_CODE_BYTES)),
            },
            timestamp_ms: 0,
        };
        assert!(h.handle_input_with(&key, |_| Ok(())).is_ok());
    }

    /// ClipboardFormat::Text is a text payload, not an opaque byte bag. The
    /// previous lossy conversion silently replaced malformed sequences and put
    /// different bytes on the host clipboard than the peer sent.
    #[test]
    fn invalid_utf8_text_clipboard_is_rejected_before_os_injection() {
        let h = InputHandler::new();
        let sync = ClipboardSync {
            format: ClipboardFormat::Text,
            data: vec![b'a', 0xff, b'b'],
        };
        let err = h
            .handle_clipboard(&sync)
            .expect_err("invalid UTF-8 text clipboard must fail");
        assert!(
            err.to_string().contains("valid UTF-8"),
            "unexpected error: {err}"
        );
    }
}
