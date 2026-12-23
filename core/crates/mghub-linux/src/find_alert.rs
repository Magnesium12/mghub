//! Full-screen find/ring alert for the Linux desktop.
//!
//! A peer's find request opens a modal fullscreen window and periodically
//! plays a system alarm sound until the user stops it. Sound playback is
//! best-effort because available players/sound themes vary by desktop.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::commands;
use crate::config::ui;

/// Show the fullscreen find alert for `peer_name` and return its window.
pub fn show(parent: &adw::ApplicationWindow, peer_name: &str) -> gtk::Window {
    let window = gtk::Window::builder()
        .title("Find my device")
        .modal(true)
        .default_width(ui::FIND_ALERT_WIDTH)
        .default_height(ui::FIND_ALERT_HEIGHT)
        .build();
    window.set_transient_for(Some(parent));
    window.add_css_class("find-alert");

    let content = gtk::Box::new(gtk::Orientation::Vertical, ui::FIND_ALERT_SPACING);
    content.set_valign(gtk::Align::Center);
    content.set_halign(gtk::Align::Center);
    content.set_margin_top(ui::FIND_ALERT_MARGIN);
    content.set_margin_bottom(ui::FIND_ALERT_MARGIN);
    content.set_margin_start(ui::FIND_ALERT_MARGIN);
    content.set_margin_end(ui::FIND_ALERT_MARGIN);

    let title = gtk::Label::new(Some("Find my device"));
    title.add_css_class("title-1");
    content.append(&title);
    let message = gtk::Label::new(Some(&format!("{peer_name} is looking for this device")));
    message.add_css_class("title-3");
    message.set_wrap(true);
    message.set_justify(gtk::Justification::Center);
    content.append(&message);

    let stop = gtk::Button::with_label("Stop");
    stop.add_css_class("suggested-action");
    stop.add_css_class("pill");
    stop.set_halign(gtk::Align::Center);
    {
        let window = window.clone();
        stop.connect_clicked(move |_| window.close());
    }
    content.append(&stop);
    window.set_child(Some(&content));

    // Keep the repeat timer alive with the window and cancel it on close.
    let timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    play_alarm();
    let repeat = timer.clone();
    let source = glib::timeout_add_seconds_local(ui::FIND_ALERT_INTERVAL_SECS, move || {
        play_alarm();
        let _ = &repeat;
        glib::ControlFlow::Continue
    });
    *timer.borrow_mut() = Some(source);
    let close_timer = timer;
    window.connect_close_request(move |_| {
        if let Some(source) = close_timer.borrow_mut().take() {
            source.remove();
        }
        glib::Propagation::Proceed
    });

    window.fullscreen();
    window.present();
    window
}

fn play_alarm() {
    if spawn_first(&[
        ("canberra-gtk-play", &["-i", "phone-incoming-call"]),
        (
            "paplay",
            &["/usr/share/sounds/freedesktop/stereo/alarm-clock-elapsed.oga"],
        ),
        (
            "paplay",
            &["/usr/share/sounds/freedesktop/stereo/complete.oga"],
        ),
    ]) {
        return;
    }
    // Last resort on minimal systems.
    if let Some(mut command) = commands::command("beep") {
        let _ = command.spawn();
    }
}

fn spawn_first(candidates: &[(&str, &[&str])]) -> bool {
    for (program, args) in candidates {
        let Some(mut command) = commands::command(program) else {
            continue;
        };
        let result = command
            .args(*args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if result.is_ok() {
            return true;
        }
    }
    false
}
