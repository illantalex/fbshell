//! fbshell-sdk: write apps for fbshell, the small phone UI.
//!
//! An fbshell app is an ordinary terminal program: fbshell runs it in its terminal view
//! (40x23 cells on a 240x320 screen) and passes keys and, while the program asks for xterm
//! mouse reports, touches. This crate makes such programs feel like phone apps:
//!
//! - [`ui`]: a cell screen with immediate-mode widgets (buttons, toggles, sliders, lists,
//!   text fields, big digits) driven by the keypad, a jog dial or touch;
//! - [`device`]: the phone's hardware through standard Linux interfaces (backlight and LEDs,
//!   ALSA mixer, WAV and Opus recording, V4L2 FM tuner and camera, Wi-Fi through wpa_supplicant, time zone,
//!   power and kexec, Bluetooth headphones);
//! - [`picture`], [`image`]: pictures over the cells (a viewfinder), camera frames and photos;
//! - [`player`]: a whole player app around a program that plays;
//! - [`service`], [`text`]: an app with a service in the background, and texts for the cells.
//!
//! Add the app to fbshell's launcher.conf (`My app = /usr/local/bin/my-app`).

pub mod device;
pub mod image;
pub mod picture;
pub mod player;
pub mod service;
pub mod text;
pub mod ui;
