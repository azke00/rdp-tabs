//! 把一條連線畫在分頁中，並把滑鼠與鍵盤送往遠端。

use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, ColorImage, CursorIcon, CustomCursorImage, Pos2, Rect, Sense, TextureHandle, TextureOptions, Vec2};
use ironrdp::input::{MouseButton, MousePosition, Operation, Scancode, WheelRotations};

use crate::{
    keyboard::{self, Key},
    model::Connection,
    session::{Pointer, Session, valid_size},
};

const RESIZE_DELAY: Duration = Duration::from_millis(400);

/// 由遠端畫面攔截、交給主程式處理的快速鍵。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shortcut {
    ToggleFullscreen,
    NextTab,
    PreviousTab,
}

/// 要顯示的系統指標。使用真正的系統指標而不是畫在畫面上，
/// 否則在遠端桌面裡再執行本程式時，外層會同時看到兩個指標。
#[derive(Clone, Debug, Default, PartialEq)]
enum Cursor {
    #[default]
    Arrow,
    Hidden,
    Image(CustomCursorImage),
}

impl From<&Pointer> for Cursor {
    fn from(pointer: &Pointer) -> Self {
        let p = match pointer {
            Pointer::Default => return Self::Arrow,
            Pointer::Hidden => return Self::Hidden,
            Pointer::Bitmap(p) => p,
        };
        // 主機也會以空白或全透明的圖案表示隱藏
        if p.bitmap_data.chunks_exact(4).all(|px| px[3] == 0) {
            return Self::Hidden;
        }
        if p.bitmap_data.len() != usize::from(p.width) * usize::from(p.height) * 4 {
            return Self::Arrow;
        }
        Self::Image(CustomCursorImage {
            rgba: p.bitmap_data.as_slice().into(),
            size: [p.width, p.height],
            // 熱點超出圖案時系統會拒絕建立指標
            hotspot: [p.hotspot_x.min(p.width - 1), p.hotspot_y.min(p.height - 1)],
        })
    }
}

/// 遠端桌面的解析度與縮放百分比。
pub type Desktop = ((u16, u16), u32);

#[derive(Default)]
pub struct View {
    texture: Option<TextureHandle>,
    cursor: Cursor,
    /// 尚未套用的新指標
    new_pointer: Option<Pointer>,
    had_focus: bool,
    /// 目前從遠端畫面內按下、尚未放開的滑鼠按鍵數
    buttons_down: u32,
    /// 已向主機要求的解析度與縮放百分比
    asked: Desktop,
    /// 實際送出的解析度，見 [`nudge`]
    sent_size: (u16, u16),
    wanted: Option<(Desktop, Instant)>,
    wheel: Vec2,
}

impl View {
    /// 每次連上時呼叫。引擎自行重新連線時用的是連線當初的設定，之後的變更要再送一次。
    pub fn connected(&mut self, desktop: Desktop) {
        self.asked = desktop;
        self.sent_size = desktop.0;
        self.wanted = None;
    }

    /// 最後一次送給主機的解析度與縮放百分比。
    pub fn sent(&self) -> Desktop {
        (self.sent_size, self.asked.1)
    }

    pub fn set_pointer(&mut self, pointer: Pointer) {
        self.new_pointer = Some(pointer);
    }

    /// 是否已有遠端畫面可顯示。
    pub fn ready(&self) -> bool {
        self.texture.is_some()
    }

    fn upload(&mut self, ctx: &egui::Context, session: &Session) {
        let mut frame = session.frame.lock().unwrap();
        let Some([x0, y0, x1, y1]) = frame.dirty.take() else { return };
        let size = [frame.width, frame.height];
        match &mut self.texture {
            Some(t) if t.resolution() == size => {
                let mut pixels = Vec::with_capacity((x1 - x0) * (y1 - y0));
                for y in y0..y1 {
                    pixels.extend_from_slice(&frame.pixels[y * size[0] + x0..y * size[0] + x1]);
                }
                t.set_partial([x0, y0], ColorImage::new([x1 - x0, y1 - y0], pixels), TextureOptions::LINEAR);
            }
            _ => {
                let image = ColorImage::new(size, frame.pixels.clone());
                self.texture = Some(ctx.load_texture("desktop", image, TextureOptions::LINEAR));
            }
        }
    }

    /// 失去焦點或切換分頁時呼叫。
    pub fn blur(&mut self, session: &mut Session) {
        if self.had_focus || self.buttons_down > 0 {
            session.release_all();
        }
        self.had_focus = false;
        self.buttons_down = 0;
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        session: &mut Session,
        conn: &Connection,
        grab_focus: bool,
        enabled: bool,
    ) -> Option<Shortcut> {
        let ctx = ui.ctx().clone();
        self.upload(&ctx, session);
        if let Some(p) = self.new_pointer.take() {
            // egui 以記憶體位址判斷指標是否改變。每個畫面最多換一次，且先建立新的再釋放舊的，
            // 新圖案才不會用到舊圖案的位址而被當成沒有改變
            self.cursor = Cursor::from(&p);
        }
        let area = ui.available_rect_before_wrap();
        let response = ui.interact(area, ui.scope_id().with("remote"), Sense::click_and_drag());
        ui.painter().rect_filled(area, 0.0, Color32::BLACK);

        let ppp = ctx.pixels_per_point();
        let (scale, magnify) = zoom(conn, ppp);
        let pixels = if conn.fit_window {
            area.size() * ppp / magnify
        } else {
            Vec2::new(conn.width.into(), conn.height.into())
        };
        self.request_resize(&ctx, session, (valid_size(pixels.x, pixels.y), scale));

        let Some(texture) = &self.texture else { return None };
        let remote = texture.resolution_vec2();
        let rect = fit(area, remote * magnify / ppp);
        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        ui.painter().image(texture.id(), rect, uv, Color32::WHITE);

        if enabled && (grab_focus || response.is_pointer_button_down_on()) {
            response.request_focus();
        }
        let focus = enabled && response.has_focus();
        if focus && !self.had_focus {
            keyboard::drain();
            let (scroll, num, caps) = keyboard::lock_state();
            session.sync_locks(scroll, num, caps);
        } else if !focus {
            self.blur(session);
        }
        self.had_focus = focus;
        keyboard::set_capture(focus);

        let to_remote = |p: Pos2| {
            let v = (p - rect.min) / rect.size() * remote;
            MousePosition {
                x: v.x.clamp(0.0, remote.x - 1.0) as u16,
                y: v.y.clamp(0.0, remote.y - 1.0) as u16,
            }
        };
        let mut shortcut = None;
        if enabled {
            self.mouse(&ctx, session, response.contains_pointer(), rect, to_remote);
        }
        if focus {
            shortcut = keys(session);
            ctx.input(|i| {
                for e in &i.events {
                    if let egui::Event::Text(t) = e {
                        for c in t.chars() {
                            session.push(Operation::UnicodeKeyPressed(c));
                            session.push(Operation::UnicodeKeyReleased(c));
                        }
                    }
                }
            });
        }
        session.flush();
        if session.has_pending_input() {
            ctx.request_repaint_after(Duration::from_millis(5));
        }

        if enabled && response.hover_pos().is_some_and(|p| rect.contains(p)) {
            match &self.cursor {
                Cursor::Arrow => {}
                Cursor::Hidden => ctx.set_cursor_icon(CursorIcon::None),
                Cursor::Image(image) => ctx.set_cursor_image(Some(image.clone())),
            }
        }
        shortcut
    }

    fn mouse(
        &mut self,
        ctx: &egui::Context,
        session: &mut Session,
        hovered: bool,
        rect: Rect,
        to_remote: impl Fn(Pos2) -> MousePosition,
    ) {
        ctx.input(|i| {
            for event in &i.events {
                match *event {
                    egui::Event::PointerMoved(p) if self.buttons_down > 0 || (hovered && rect.contains(p)) => {
                        session.push(Operation::MouseMove(to_remote(p)));
                    }
                    egui::Event::PointerButton { pos, button, pressed, .. } => {
                        let button = match button {
                            egui::PointerButton::Primary => MouseButton::Left,
                            egui::PointerButton::Secondary => MouseButton::Right,
                            egui::PointerButton::Middle => MouseButton::Middle,
                            egui::PointerButton::Extra1 => MouseButton::X1,
                            egui::PointerButton::Extra2 => MouseButton::X2,
                        };
                        if pressed && hovered && rect.contains(pos) {
                            self.buttons_down += 1;
                            session.push(Operation::MouseMove(to_remote(pos)));
                            session.push(Operation::MouseButtonPressed(button));
                        } else if !pressed && self.buttons_down > 0 {
                            self.buttons_down -= 1;
                            session.push(Operation::MouseMove(to_remote(pos)));
                            session.push(Operation::MouseButtonReleased(button));
                        }
                    }
                    egui::Event::MouseWheel { unit, delta, .. } if hovered => {
                        self.wheel += delta
                            * match unit {
                                egui::MouseWheelUnit::Point => 120.0 / 50.0,
                                egui::MouseWheelUnit::Line => 120.0,
                                egui::MouseWheelUnit::Page => 360.0,
                            };
                    }
                    _ => {}
                }
            }
        });
        for (value, is_vertical, sign) in [(&mut self.wheel.y, true, 1.0), (&mut self.wheel.x, false, -1.0)] {
            // 單一 PDU 最多只能帶約正負 255
            while value.abs() >= 1.0 {
                let step = value.trunc().clamp(-240.0, 240.0);
                *value -= step;
                let rotation_units = (step * sign) as i16;
                session.push(Operation::WheelRotations(WheelRotations { is_vertical, rotation_units }));
            }
        }
    }

    fn request_resize(&mut self, ctx: &egui::Context, session: &Session, desktop: Desktop) {
        if desktop == self.asked {
            self.wanted = None;
            return;
        }
        // 等視窗大小穩定後才通知遠端
        match self.wanted {
            Some((d, since)) if d == desktop => {
                let (size, scale) = (nudge(desktop.0, self.sent_size), desktop.1);
                if since.elapsed() >= RESIZE_DELAY && session.resize(size.0, size.1, scale) {
                    self.asked = desktop;
                    self.sent_size = size;
                    self.wanted = None;
                } else {
                    ctx.request_repaint_after(Duration::from_millis(50));
                }
            }
            _ => {
                self.wanted = Some((desktop, Instant::now()));
                ctx.request_repaint_after(RESIZE_DELAY);
            }
        }
    }
}

/// 只有比例改變時，主機不一定會回應，引擎等不到就會重新連線。
/// 讓高度差 1 像素，主機就必須重設畫面，新的比例也一併生效。
fn nudge(size: (u16, u16), sent: (u16, u16)) -> (u16, u16) {
    match size {
        _ if size != sent => size,
        // 200 是允許的最小高度
        (w, 200) => (w, 201),
        (w, h) => (w, h - 1),
    }
}

pub fn scale_percent(ppp: f32) -> u32 {
    (ppp * 100.0).round().clamp(100.0, 500.0) as u32
}

/// 要求遠端使用的縮放百分比，以及在本機把畫面放大的倍率。
pub fn zoom(conn: &Connection, ppp: f32) -> (u32, f32) {
    match conn.scale {
        0 => (scale_percent(ppp), 1.0),
        percent if conn.magnify => (100, f32::from(percent) / 100.0),
        percent => (percent.into(), 1.0),
    }
}

/// 置中；放不下時等比例縮小，但不放大。對齊整數點以保持文字清晰。
fn fit(area: Rect, size: Vec2) -> Rect {
    let scale = (area.width() / size.x).min(area.height() / size.y).min(1.0);
    let size = size * scale;
    let min = area.min + ((area.size() - size) / 2.0).max(Vec2::ZERO).floor();
    Rect::from_min_size(min, size)
}

fn keys(session: &mut Session) -> Option<Shortcut> {
    let mut shortcut = None;
    let mut held = Held::default();
    held.load(session);
    for key in keyboard::drain() {
        match key {
            Key::Pause => session.press_pause(),
            Key::PrintScreen => {
                let k = Scancode::from_u8(true, 0x37);
                session.push(Operation::KeyPressed(k));
                session.push(Operation::KeyReleased(k));
            }
            Key::Scan { code, extended, down } => {
                match code {
                    0x1D => held.ctrl = down,
                    0x38 => held.alt = down,
                    _ => {}
                }
                if down && held.ctrl && held.alt {
                    let action = match (code, extended) {
                        (0x4F, true) => {
                            session.ctrl_alt_del();
                            held = Held::default();
                            continue;
                        }
                        (0x1C, _) => Some(Shortcut::ToggleFullscreen),
                        _ if keyboard::is_break(code, extended) => Some(Shortcut::ToggleFullscreen),
                        (0x51, true) => Some(Shortcut::NextTab),
                        (0x49, true) => Some(Shortcut::PreviousTab),
                        _ => None,
                    };
                    if action.is_some() {
                        session.release_all();
                        shortcut = action;
                        held = Held::default();
                        continue;
                    }
                }
                let k = Scancode::from_u8(extended, code);
                session.push(if down { Operation::KeyPressed(k) } else { Operation::KeyReleased(k) });
            }
        }
    }
    shortcut
}

#[derive(Default)]
struct Held {
    ctrl: bool,
    alt: bool,
}

impl Held {
    fn load(&mut self, session: &Session) {
        let on = |code| [false, true].iter().any(|e| session.is_pressed(Scancode::from_u8(*e, code)));
        self.ctrl = on(0x1D);
        self.alt = on(0x38);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ironrdp::graphics::pointer::DecodedPointer;

    use super::*;

    #[test]
    fn fits_without_enlarging() {
        let area = Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(100.0, 100.0));
        assert_eq!(fit(area, Vec2::new(50.0, 20.0)), Rect::from_min_size(Pos2::new(35.0, 60.0), Vec2::new(50.0, 20.0)));
        assert_eq!(fit(area, Vec2::new(200.0, 100.0)), Rect::from_min_size(Pos2::new(10.0, 45.0), Vec2::new(100.0, 50.0)));
    }

    #[test]
    fn zoom_is_done_by_host_or_locally() {
        let zoom = |scale, magnify| zoom(&Connection { scale, magnify, ..Default::default() }, 1.25);
        assert_eq!(zoom(0, false), (125, 1.0));
        assert_eq!(zoom(0, true), (125, 1.0));
        assert_eq!(zoom(150, false), (150, 1.0));
        // 主機也縮放的話會放大兩次
        assert_eq!(zoom(150, true), (100, 1.5));
    }

    #[test]
    fn same_size_is_nudged() {
        assert_eq!(nudge((800, 600), (1024, 768)), (800, 600));
        assert_eq!(nudge((800, 600), (800, 600)), (800, 599));
        assert_eq!(nudge((800, 600), (800, 599)), (800, 600));
        assert_eq!(nudge((200, 200), (200, 200)), (200, 201));
    }

    #[test]
    fn remote_pointer_becomes_system_cursor() {
        let bitmap = |width, height, hotspot_x, data: &[u8]| {
            Cursor::from(&Pointer::Bitmap(Arc::new(DecodedPointer { width, height, hotspot_x, hotspot_y: 0, bitmap_data: data.to_vec() })))
        };
        assert_eq!(Cursor::from(&Pointer::Default), Cursor::Arrow);
        assert_eq!(Cursor::from(&Pointer::Hidden), Cursor::Hidden);
        // 空白與全透明的圖案都是隱藏，不可顯示成箭頭
        assert_eq!(bitmap(0, 0, 0, &[]), Cursor::Hidden);
        assert_eq!(bitmap(2, 1, 0, &[9, 9, 9, 0, 0, 0, 0, 0]), Cursor::Hidden);
        assert_eq!(bitmap(2, 2, 0, &[1, 2, 3, 255]), Cursor::Arrow);
        let Cursor::Image(image) = bitmap(2, 1, 7, &[1, 2, 3, 255, 0, 0, 0, 0]) else { panic!() };
        assert_eq!((image.size, image.hotspot, image.rgba.len()), ([2, 1], [1, 0], 8));
    }
}
