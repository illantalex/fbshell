//! Power: power off, reboot, or restart Linux with kexec, each after a confirmation.
//!
//! The actions come from /etc/fbshell/power.conf if it exists, one per line,
//! `Name = command`; a line `@kexec` adds "Restart Linux" for each kernel and device tree in
//! /boot. Without the file: Power off (poweroff), Reboot (reboot) and the kexec entries.

use fbshell_sdk::device::power::{self, KexecTarget};
use fbshell_sdk::ui::{fit, App, Flow, Frame, Rect};
use std::fs;

const CONF: &str = "/etc/fbshell/power.conf";

#[derive(Clone)]
enum Action {
    Command(String),
    Kexec(KexecTarget),
}

struct Entry {
    name: String,
    detail: String,
    action: Action,
}

fn kexec_entries() -> Vec<Entry> {
    power::kexec_targets()
        .into_iter()
        .map(|t| Entry {
            name: format!("Restart Linux: {}", t.name()),
            detail: format!("kexec {}", t.kernel.display()),
            action: Action::Kexec(t),
        })
        .collect()
}

fn load() -> Vec<Entry> {
    let text = fs::read_to_string(CONF).unwrap_or_else(|_| "Power off = poweroff\nReboot = reboot\n@kexec\n".into());
    let mut v = Vec::new();
    for line in text.lines() {
        let l = line.split_once('#').map_or(line, |(a, _)| a).trim();
        if l == "@kexec" {
            v.extend(kexec_entries());
        } else if let Some((name, cmd)) = l.split_once('=') {
            let (name, cmd) = (name.trim(), cmd.trim());
            if !name.is_empty() && !cmd.is_empty() {
                v.push(Entry { name: name.into(), detail: cmd.into(), action: Action::Command(cmd.into()) });
            }
        }
    }
    v
}

fn main() -> std::io::Result<()> {
    let entries = load();
    let items: Vec<(String, String)> = entries.iter().map(|e| (e.name.clone(), e.detail.clone())).collect();
    let (mut sel, mut top) = (0usize, 0usize);
    let mut confirm: Option<usize> = None;
    let mut going: Option<usize> = None;
    let mut error = String::new();

    App::new()?.run(|f: &mut Frame| {
        f.header("Power");
        let t = f.theme();
        if let Some(i) = going.take() {
            // drawn as "please wait" in the frame before: act now
            let r = match &entries[i].action {
                Action::Command(c) => power::run(c),
                Action::Kexec(k) => power::kexec(k),
            };
            if let Err(e) = r {
                error = e.to_string();
                confirm = None;
            }
        }
        match confirm {
            None => {
                if entries.is_empty() {
                    f.label(2, 3, "No power actions", t.dim);
                }
                if let Some(i) = f.list(Rect::new(0, 2, 40, 18), &items, &mut sel, &mut top) {
                    confirm = Some(i);
                    error.clear();
                    f.set_focus(1); // Cancel, on the confirmation page
                }
                if !error.is_empty() {
                    f.label(1, 21, &fit(&error, 38), t.bad);
                }
            }
            Some(i) => {
                if f.back() {
                    confirm = None;
                    return Flow::Continue;
                }
                f.label_centered(Rect::new(0, 5, 40, 1), &fit(&entries[i].name, 38), t.fg);
                if let Action::Kexec(_) = entries[i].action {
                    f.label_centered(Rect::new(0, 7, 40, 1), "Linux restarts at once:", t.dim);
                    f.label_centered(Rect::new(0, 8, 40, 1), "programs are not closed first.", t.dim);
                }
                let b = Rect::new(2, 11, 36, 4).columns(2, 2);
                if f.button(b[0], "Yes") {
                    going = Some(i);
                    f.request_frame();
                }
                if f.button(b[1], "Cancel") {
                    confirm = None;
                }
                if going.is_some() {
                    f.label_centered(Rect::new(0, 17, 40, 1), "Please wait...", t.fg);
                }
            }
        }
        Flow::Continue
    })
}
