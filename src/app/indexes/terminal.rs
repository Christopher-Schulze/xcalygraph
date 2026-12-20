//! Terminal-only graph browser. Pipes, JSON Lines and noninteractive sessions bypass it.
use std::io::{self, IsTerminal, Write};
use std::path::Path;

use super::{Entry, Removal, age, display_path, graph_name, remove};
use crate::app::progress::byte_count;

pub(super) fn interactive() -> bool {
    io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && std::env::var("TERM")
            .is_ok_and(|term| !term.is_empty() && !term.eq_ignore_ascii_case("dumb"))
        && std::env::var_os("CI").is_none()
}

struct Screen(libc::termios);

impl Screen {
    fn enter() -> io::Result<Self> {
        let mut saved = std::mem::MaybeUninit::uninit();
        // SAFETY: tcgetattr initializes the supplied termios on success.
        if unsafe { libc::tcgetattr(0, saved.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the successful call above initialized the entire value.
        let original = unsafe { saved.assume_init() };
        let mut mode = original;
        mode.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN);
        mode.c_iflag &= !libc::IXON;
        mode.c_cc[libc::VMIN] = 1;
        mode.c_cc[libc::VTIME] = 0;
        // SAFETY: mode is a copy of the current settings with valid flag changes.
        if unsafe { libc::tcsetattr(0, libc::TCSANOW, &mode) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let screen = Self(original);
        io::stdout().write_all(b"\x1b[?1049h\x1b[?25l")?;
        Ok(screen)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // Discard queued browser keys when returning to the shell. On Darwin this also
        // prevents PENDIN from being set as canonical mode resumes.
        // SAFETY: restore the settings captured from this terminal on entry.
        unsafe { libc::tcsetattr(0, libc::TCSAFLUSH, &self.0) };
        let mut out = io::stdout().lock();
        let _ = out.write_all(b"\x1b[0m\x1b[?25h\x1b[?1049l");
        let _ = out.flush();
    }
}

fn dimensions() -> (usize, usize) {
    let mut size = libc::winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: TIOCGWINSZ writes a winsize into the supplied writable pointer.
    if unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &mut size) } == 0
        && size.ws_col > 0
        && size.ws_row > 0
    {
        return (usize::from(size.ws_col), usize::from(size.ws_row));
    }
    (80, 24)
}

fn byte() -> io::Result<u8> {
    let mut key = 0u8;
    // SAFETY: key has exactly one writable byte. Unbuffered reads keep poll accurate after Esc.
    match unsafe { libc::read(0, (&raw mut key).cast(), 1) } {
        1 => Ok(key),
        0 => Ok(4),
        _ => Err(io::Error::last_os_error()),
    }
}

fn key() -> io::Result<u8> {
    let first = byte()?;
    if first != 27 {
        return Ok(first);
    }
    let mut request = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    for part in 0..2 {
        // SAFETY: request points at a single pollfd. A lone Escape never blocks.
        if unsafe { libc::poll(&mut request, 1, 50) } <= 0 {
            return Ok(27);
        }
        match (part, byte()?) {
            (0, b'[' | b'O') => {}
            (1, b'A') => return Ok(b'k'),
            (1, b'B') => return Ok(b'j'),
            _ => return Ok(27),
        }
    }
    Ok(27)
}

/// Clip from the left so siblings keep their distinguishing directory names.
fn line(out: &mut String, text: &str, width: usize) {
    let mut remaining = width.saturating_sub(2);
    let mut start = text.len();
    for (offset, ch) in text.char_indices().rev() {
        let cells = if ch.is_ascii() { 1 } else { 2 };
        if cells > remaining {
            break;
        }
        remaining -= cells;
        start = offset;
    }
    if start > 0 {
        out.push('…');
    }
    out.push_str(&text[start..]);
    out.push_str("\x1b[0m\r\n");
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    List,
    Details,
    Confirm,
    Search,
}

pub(super) fn browse(entries: &mut Vec<Entry>, base: &Path) -> io::Result<()> {
    let _screen = Screen::enter()?;
    let accent = if std::env::var_os("NO_COLOR").is_none() {
        "\x1b[1;36m"
    } else {
        "\x1b[1m"
    };
    let mut selected = 0usize;
    let mut view = View::List;
    let mut filter = String::new();
    let mut notice = "";
    loop {
        let visible: Vec<_> = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                filter.is_empty()
                    || entry
                        .root
                        .to_string_lossy()
                        .to_lowercase()
                        .contains(&filter)
            })
            .map(|(index, _)| index)
            .collect();
        selected = selected.min(visible.len().saturating_sub(1));
        let current = visible.get(selected).copied();
        let (width, height) = dimensions();
        let mut frame = String::from("\x1b[H\x1b[2J");
        frame.push_str(accent);
        let total = byte_count(entries.iter().map(|entry| entry.bytes).sum());
        line(
            &mut frame,
            &format!(
                "  SilphScope   /   Graphs     {}   ·   {total}",
                entries.len()
            ),
            width,
        );
        line(&mut frame, &format!("  {}", display_path(base)), width);
        frame.push_str("\r\n");
        if let Some(index) = current
            && matches!(view, View::Details | View::Confirm)
        {
            let entry = &entries[index];
            frame.push_str(&format!("  {}\r\n", display_path(&entry.root)));
            line(
                &mut frame,
                &format!(
                    "  Graph   {}",
                    display_path(Path::new(&graph_name(&entry.root)))
                ),
                width,
            );
            let location = if entry.dir.starts_with(base) {
                "Current"
            } else {
                "Legacy"
            };
            line(
                &mut frame,
                &format!(
                    "  {location}   ·   {}   ·   {}{}",
                    byte_count(entry.bytes),
                    age(entry.used),
                    entry.state.suffix()
                ),
                width,
            );
            frame.push_str("\r\n");
            if view == View::Confirm {
                frame.push_str("\x1b[1m  Remove this graph?   [y/N]\x1b[0m");
            } else {
                frame.push_str("  \x1b[7m Remove \x1b[0m   Enter   ·   Esc back   ·   q quit");
            }
        } else {
            let count = (height.saturating_sub(7) / 3).max(1);
            let start = selected
                .saturating_sub(count / 2)
                .min(visible.len().saturating_sub(count));
            for (position, &index) in visible.iter().enumerate().skip(start).take(count) {
                let entry = &entries[index];
                if position == selected {
                    frame.push_str(accent);
                    frame.push_str("> ");
                } else {
                    frame.push_str("  ");
                }
                line(
                    &mut frame,
                    &display_path(&entry.root),
                    width.saturating_sub(2),
                );
                let storage = if entry.dir.starts_with(base) {
                    ""
                } else {
                    "   legacy"
                };
                let state = entry.state.suffix();
                line(
                    &mut frame,
                    &format!(
                        "    {}   ·   {}   ·   {}{state}{storage}",
                        display_path(Path::new(&graph_name(&entry.root))),
                        byte_count(entry.bytes),
                        age(entry.used)
                    ),
                    width,
                );
                frame.push_str("\r\n");
            }
            if current.is_none() {
                line(
                    &mut frame,
                    if entries.is_empty() {
                        "  No graphs"
                    } else {
                        "  No matches"
                    },
                    width,
                );
            }
            if view == View::Search || !filter.is_empty() {
                line(&mut frame, &format!("  / {filter}"), width);
            }
            line(&mut frame, notice, width);
            if view == View::Search {
                frame.push_str("  Enter apply   ·   Esc clear");
            } else {
                frame.push_str("  ↑↓ move   Enter details   / search   q quit");
            }
        }
        let mut out = io::stdout().lock();
        out.write_all(frame.as_bytes())?;
        out.flush()?;
        drop(out);
        notice = "";
        match (view, key()?) {
            (_, 3 | 4) => return Ok(()),
            (View::Search, b'\n' | b'\r') => view = View::List,
            (View::Search, 127 | 8) => {
                filter.pop();
                selected = 0;
            }
            (View::Search, ch @ 32..=126) => {
                filter.push(char::from(ch.to_ascii_lowercase()));
                selected = 0;
            }
            (View::List, 27) if filter.is_empty() => return Ok(()),
            (_, b'q') => return Ok(()),
            (View::Confirm, b'y' | b'Y') => {
                if let Some(index) = current {
                    let entry = &entries[index];
                    notice = match remove(&entry.dir, Some(&entry.root), false)? {
                        Removal::Deleted(..) => {
                            entries.remove(index);
                            "  Graph removed"
                        }
                        Removal::Busy => "  Graph in use. Try again later.",
                        Removal::Unverified => "  Ownership unverified. Kept.",
                        Removal::Kept => "  Graph no longer available.",
                    };
                }
                view = View::List;
            }
            (View::Confirm, _) => view = View::Details,
            (View::Details, 27) => view = View::List,
            (_, 27) => {
                filter.clear();
                selected = 0;
                view = View::List;
            }
            (View::List, b'/') => view = View::Search,
            (View::List, b'j') => selected = selected.saturating_add(1),
            (View::List, b'k') => selected = selected.saturating_sub(1),
            (View::List, b'\n' | b'\r') if current.is_some() => view = View::Details,
            (View::Details, b'\n' | b'\r' | b'r') => view = View::Confirm,
            _ => {}
        }
    }
}
