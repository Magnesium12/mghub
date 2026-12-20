//! A minimal QR display widget: draws a [`QrMatrix`] on a GTK drawing area.
//! Rendering happens with Cairo directly so the app needs no QR dependency
//! beyond `mghub-core`.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::cairo;
use gtk::prelude::*;

use mghub_core::qr::{encode, QrMatrix};

use crate::config::ui;

/// Size of the widget in logical pixels (square).
const QR_SIZE: i32 = ui::QR_SIZE;
/// Quiet zone around the code, in modules (spec recommends 4).
const QUIET_ZONE: usize = ui::QR_QUIET_ZONE;

struct Inner {
    matrix: Option<QrMatrix>,
}

/// Widget handle with a `set_payload` method.
#[derive(Clone)]
pub struct QrView {
    pub area: gtk::DrawingArea,
    inner: Rc<RefCell<Inner>>,
}

impl QrView {
    pub fn new() -> Self {
        let area = gtk::DrawingArea::new();
        area.set_content_width(QR_SIZE);
        area.set_content_height(QR_SIZE);
        area.set_halign(gtk::Align::Center);
        area.set_hexpand(false);
        area.set_vexpand(false);

        let inner = Rc::new(RefCell::new(Inner { matrix: None }));
        let draw_inner = inner.clone();
        area.set_draw_func(move |_, cr, width, height| {
            draw(cr, width, height, draw_inner.borrow().matrix.as_ref());
        });

        Self { area, inner }
    }

    /// Encode `payload` as a QR code and redraw; `None` clears the widget.
    pub fn set_payload(&self, payload: Option<&str>) {
        let matrix = payload.and_then(|text| encode(text).ok());
        self.inner.borrow_mut().matrix = matrix;
        self.area.queue_draw();
    }
}

/// Paint background + modules, scaled and centred in the widget.
fn draw(cr: &cairo::Context, width: i32, height: i32, matrix: Option<&QrMatrix>) {
    let w = width as f64;
    let h = height as f64;

    // White background with rounded corners (QR scanners need the light field).
    let radius = ui::QR_CORNER_RADIUS;
    rounded_rect(cr, 0.0, 0.0, w, h, radius);
    cr.set_source_rgb(1.0, 1.0, 1.0);
    let _ = cr.fill();

    let Some(matrix) = matrix else { return };

    let total = (matrix.size + QUIET_ZONE * 2) as f64;
    let side = w.min(h);
    let cell = (side / total).floor().max(1.0);
    let used = cell * total;
    // Centre the (possibly rounded-down) code inside the widget.
    let offset_x = (w - used) / 2.0 + cell * QUIET_ZONE as f64;
    let offset_y = (h - used) / 2.0 + cell * QUIET_ZONE as f64;

    cr.set_source_rgb(0.0, 0.0, 0.0);
    for y in 0..matrix.size {
        for x in 0..matrix.size {
            if matrix.is_dark(x, y) {
                cr.rectangle(
                    offset_x + x as f64 * cell,
                    offset_y + y as f64 * cell,
                    cell,
                    cell,
                );
            }
        }
    }
    let _ = cr.fill();
}

/// Path for a rounded rectangle using arcs at the four corners.
fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    use std::f64::consts::PI;
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * PI / 2.0);
    cr.close_path();
}
