//! The terminal tuigram draws on: ratatui's crossterm backend, with each cell
//! sent where ratatui laid it out however the terminal lays out graphemes.

use std::borrow::Cow;
use std::cell::RefCell;
use std::io::{self, Stdout, Write, stdout};
use std::rc::Rc;
#[cfg(unix)]
use std::sync::atomic::{AtomicI32, Ordering};

use crossterm::execute;
use crossterm::terminal::{DisableLineWrap, EnableLineWrap, EnterAlternateScreen, enable_raw_mode};
use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::{Buffer, Cell, CellDiffOption, CellWidth};
use ratatui::layout::{Position, Rect, Size};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub type Terminal = ratatui::Terminal<Crossterm<Stdout>>;

/// Takes over the terminal as `ratatui::init` does: raw mode, the alternate
/// screen, and a panic hook that puts them back before the one already set;
/// and line wrap off, so what a terminal draws past a row's end (an emoji's
/// characters drawn apart) stays on that row, where [`placed`] draws it over.
/// Until [`restore`], stderr goes nowhere (not on Windows): what a library
/// prints there, such as ICU4X in development builds, would land on the
/// screen.
pub fn init() -> Terminal {
    try_init().expect("failed to initialize terminal")
}

fn try_init() -> io::Result<Terminal> {
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        hook(info);
    }));
    enable_raw_mode()?;
    execute!(stdout(), EnterAlternateScreen, DisableLineWrap)?;
    #[cfg(unix)]
    silence(2, &STDERR);
    ratatui::Terminal::new(Crossterm::new(stdout()))
}

/// Gives the terminal back, and stderr with it, so what's printed next
/// shows. Never fails or prints: the terminal may be gone already (its window
/// closed with tuigram in it), and ratatui's `restore()` panics printing that.
pub fn restore() {
    let _ = execute!(stdout(), EnableLineWrap);
    let _ = ratatui::try_restore();
    #[cfg(unix)]
    give_back(2, &STDERR);
}

/// stderr as it was before [`init`], while it goes nowhere.
#[cfg(unix)]
static STDERR: AtomicI32 = AtomicI32::new(-1);

/// Sends what's written to `fd` to /dev/null, keeping where it went in `kept`.
#[cfg(unix)]
fn silence(fd: i32, kept: &AtomicI32) {
    if kept.load(Ordering::SeqCst) >= 0 {
        return;
    }
    // SAFETY: plain descriptor calls; each one opened here is closed or kept.
    unsafe {
        let null = libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
        if null < 0 {
            return;
        }
        let was = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3);
        if was >= 0 && libc::dup2(null, fd) >= 0 {
            kept.store(was, Ordering::SeqCst);
        } else if was >= 0 {
            libc::close(was);
        }
        libc::close(null);
    }
}

/// Puts back where `fd` went before [`silence`]. Called again, it does nothing.
#[cfg(unix)]
fn give_back(fd: i32, kept: &AtomicI32) {
    let was = kept.swap(-1, Ordering::SeqCst);
    if was >= 0 {
        // SAFETY: `was` is the copy `silence` kept, and only this closes it.
        unsafe {
            libc::dup2(was, fd);
            libc::close(was);
        }
    }
}

/// Runs `f` with stderr going nowhere. ALSA's own errors go to its handler,
/// but the libraries it loads for the device (PulseAudio's, JACK's) print
/// theirs, mostly while connecting, over the screen.
#[cfg(target_os = "linux")]
pub fn quietly<T>(f: impl FnOnce() -> T) -> T {
    quietly_on(2, &STDERR, f)
}

/// One redirect at a time: the new-message sound and a voice message can
/// open the device together, and the one that saved the other's /dev/null
/// as stderr would put it back last, for good.
#[cfg(any(target_os = "linux", all(unix, test)))]
static QUIET: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Runs `f` with `fd` going to /dev/null, and then where it went before.
#[cfg(any(target_os = "linux", all(unix, test)))]
fn quietly_on<T>(fd: i32, kept: &AtomicI32, f: impl FnOnce() -> T) -> T {
    // While the screen is up it goes nowhere already, and [`restore`] may give
    // it back meanwhile, which putting back what it was before `f` would undo.
    if kept.load(Ordering::SeqCst) >= 0 {
        return f();
    }
    let _one = QUIET.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: plain descriptor calls; the saved one is put back and both
    // descriptors closed whatever `f` returns.
    unsafe {
        let null = libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
        let saved = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3);
        if null < 0 || saved < 0 || libc::dup2(null, fd) < 0 {
            for fd in [null, saved].into_iter().filter(|&fd| fd >= 0) {
                libc::close(fd);
            }
            return f();
        }
        let out = f();
        libc::dup2(saved, fd);
        libc::close(saved);
        libc::close(null);
        out
    }
}

/// Writes `codes` to the terminal as they are, then flushes once: ones that
/// change nothing on screen, such as kitty's for sending or deleting
/// images, around a frame.
pub fn send<S: AsRef<str>>(
    terminal: &mut Terminal,
    codes: impl IntoIterator<Item = S>,
) -> io::Result<()> {
    let out = &mut terminal.backend_mut().backend;
    for code in codes {
        out.write_all(code.as_ref().as_bytes())?;
    }
    Write::flush(out)
}

/// Draws a frame as ratatui's `Terminal::draw` does, handing the backend all
/// of it ([`Crossterm.screen`]): ratatui sends only the cells that changed,
/// and of those, not the columns a wide character covers.
pub fn draw<W: Write>(
    terminal: &mut ratatui::Terminal<Crossterm<W>>,
    render: impl FnOnce(&mut ratatui::Frame),
) -> io::Result<()> {
    let screen = Rc::clone(&terminal.backend().screen);
    terminal.draw(|frame| {
        render(frame);
        keep(&mut screen.borrow_mut(), frame.buffer_mut());
    })?;
    Ok(())
}

/// ratatui's crossterm backend, drawing each frame's changes as [`placed`]
/// orders them.
pub struct Crossterm<W: Write> {
    backend: CrosstermBackend<W>,
    /// The frame whose changes are drawn next, as [`draw`] kept it: which
    /// blanks a grapheme that may be drawn wider than laid out can take.
    screen: Rc<RefCell<Buffer>>,
    /// What [`placed`] drew over, by the screen's cells: [`Plan::over`].
    over: Vec<u16>,
}

impl<W: Write> Crossterm<W> {
    pub fn new(writer: W) -> Self {
        Self {
            backend: CrosstermBackend::new(writer),
            screen: Rc::new(RefCell::new(Buffer::empty(Rect::ZERO))),
            over: Vec::new(),
        }
    }
}

impl<W: Write> Backend for Crossterm<W> {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let cells: Vec<_> = content.collect();
        let screen = self.screen.borrow();
        // Drawn without [`draw`], so its frame wasn't kept.
        if cells
            .iter()
            .any(|&(x, y, _)| !screen.area.contains(Position { x, y }))
        {
            return self.backend.draw(cells.into_iter());
        }
        let (steps, made) = placed(&cells, &screen, &mut self.over);
        let mut run = Vec::new();
        for step in steps {
            match step {
                Step::Cell(x, y, cell) => run.push((x, y, cell)),
                Step::Made(x, y, index) => run.push((x, y, &made[index])),
                // The backend moves the cursor to the first cell it's given.
                Step::Move => self.backend.draw(run.drain(..))?,
            }
        }
        self.backend.draw(run.into_iter())
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.backend.append_lines(n)
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.backend.hide_cursor()
    }

    /// Never fails: ratatui's terminal shows the cursor as it's dropped and
    /// prints why it couldn't, which, once the terminal is gone, panics. A
    /// frame drawn then fails anyway.
    fn show_cursor(&mut self) -> io::Result<()> {
        let _ = self.backend.show_cursor();
        Ok(())
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        self.backend.get_cursor_position()
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.backend.set_cursor_position(position)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.over.fill(0);
        self.backend.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        if clear_type == ClearType::All {
            self.over.fill(0);
        }
        self.backend.clear_region(clear_type)
    }

    fn size(&self) -> io::Result<Size> {
        self.backend.size()
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        self.backend.window_size()
    }

    fn flush(&mut self) -> io::Result<()> {
        Backend::flush(&mut self.backend)
    }
}

/// One thing [`Crossterm::draw`] sends.
#[derive(Debug, PartialEq)]
enum Step<'a> {
    /// A cell, at its column and row.
    Cell(u16, u16, &'a Cell),
    /// A cell [`placed`] made, of this index, at its column and row: a blank,
    /// or a grapheme cut to fit.
    Made(u16, u16, usize),
    /// The next cell is reached by moving the cursor to it.
    Move,
}

/// What to send for a frame's changed cells, on the `screen` they're part
/// of, so that each lands where ratatui laid it out however the terminal
/// lays out the graphemes they may disagree on ([`uncertain`]), and none is
/// drawn over by the next.
///
/// Terminals lay out graphemes of several characters each their own way, and
/// ratatui reserves what `unicode-width` says, which for Khmer is neither:
/// ratatui gives "នេះ" three columns and "ក្នុ" one, Ghostty both two (a
/// character after the first that has a width makes it wide), and others
/// give each character its own, three and two. A grapheme drawn narrower than
/// laid out left the rest of its columns showing what was there before,
/// since ratatui never sends them, so a Khmer chat scrolled was strewn with
/// letters of earlier lines; one drawn wider pushed what came after it right,
/// and drawn over by the next cell instead, Ghostty erased it. So such a
/// grapheme's columns are blanked first, where it covers them if it's drawn
/// as wide, it takes the blanks after it that it may need ([`widest`]), cut
/// to fit where they aren't free ([`fitted`]), and the cursor is moved to the
/// cell after it. Whatever changes in the columns it may take sends it again,
/// and once it goes, the blanks it took are sent again ([`Plan::over`]), as
/// is what follows an emoji, which terminals drawing its characters apart
/// draw over.
/// An emoji with U+FE0F (❤️) is one: ratatui sends the column behind it only
/// when that changed, right after the emoji, where the terminals that draw it
/// two columns wide put the blank a column too far.
fn placed<'a>(
    cells: &[(u16, u16, &'a Cell)],
    screen: &'a Buffer,
    over: &mut Vec<u16>,
) -> (Vec<Step<'a>>, Vec<Cell>) {
    if over.len() != screen.content.len() {
        *over = vec![0; screen.content.len()];
    }
    let mut plan = Plan {
        screen,
        over,
        steps: Vec::with_capacity(cells.len()),
        made: Vec::new(),
        last: None,
    };
    for row in cells.chunk_by(|a, b| a.1 == b.1) {
        plan.row(row);
    }
    (plan.steps, plan.made)
}

/// The cells [`placed`] sends, in order.
struct Plan<'a, 'b> {
    screen: &'a Buffer,
    /// For each of `screen`'s cells, the column past the blanks after it its
    /// grapheme was drawn over, else 0.
    over: &'b mut [u16],
    steps: Vec<Step<'a>>,
    made: Vec<Cell>,
    /// The last cell sent, and whether the cursor may not be right after it.
    last: Option<(u16, u16, bool)>,
}

impl<'a> Plan<'a, '_> {
    /// Sends a row's `changed` cells, in order, the graphemes before them
    /// that may take their columns, and what's left of others drawn over,
    /// going over the row as ratatui laid it out.
    fn row(&mut self, changed: &[(u16, u16, &'a Cell)]) {
        let y = changed[0].1;
        let area = self.screen.area;
        // Columns before `sent` went with the grapheme sent before them, and
        // those before `again` are sent again: a grapheme was drawn over them.
        let (mut sent, mut again) = (0, 0);
        let mut x = area.left();
        while x < area.right() {
            let at = changed.binary_search_by_key(&x, |&(x, _, _)| x);
            let cell = at.map_or(&self.screen[(x, y)], |i| changed[i].2);
            let laid = cell.cell_width().max(1);
            let reach = x.saturating_add(widest(cell.symbol(), laid));
            let after = x.saturating_add(laid);
            let taken = changed[changed.partition_point(|&(x, _, _)| x < after)..]
                .first()
                .is_some_and(|&(x, _, _)| x < reach);
            // A picture's pixels cover a cell ratatui skips: what's sent over it stays.
            let drawn_over = x < again && cell.diff_option != CellDiffOption::Skip;
            if x >= sent && (at.is_ok() || taken || drawn_over) {
                let (end, over) = self.place(x, y, cell, laid, reach);
                sent = end;
                again = again.max(over);
            }
            x = after;
        }
    }

    /// Sends `cell`, laid out `laid` columns wide, at its column, taking the
    /// free blanks after it up to `reach`, and says the column past its last
    /// and the column past the last that what's drawn there now or was before
    /// may have been drawn over.
    fn place(&mut self, x: u16, y: u16, cell: &'a Cell, laid: u16, reach: u16) -> (u16, u16) {
        let after = x.saturating_add(laid);
        let certain = !uncertain(cell.symbol());
        let free = (after..reach)
            .map_while(|column| self.screen.cell((column, y)))
            .take_while(|next| blank(next) && next.style() == cell.style())
            .count();
        let end = after
            .saturating_add(u16::try_from(free).unwrap_or(0))
            .min(self.screen.area.right());
        let columns = self.screen.index_of(x, y)..self.screen.index_of(x, y) + usize::from(end - x);
        let before = self.over[columns.clone()]
            .iter()
            .copied()
            .max()
            .unwrap_or(0);
        self.over[columns.clone()].fill(0);
        if certain {
            self.send(x, y, Step::Cell(x, y, cell), false);
            return (after, before.max(after));
        }
        if end > after {
            self.over[columns.start] = end;
        }
        let joining = cell.symbol().chars().next().is_some_and(joins);
        let behind = x.saturating_add(u16::from(!joining))..after.min(self.screen.area.right());
        if !behind.is_empty() {
            let mut blank = Cell::new(" ");
            blank.set_style(cell.style());
            let index = self.made(blank);
            for column in behind {
                self.send(column, y, Step::Made(column, y, index), false);
            }
        }
        for column in after..end {
            self.send(
                column,
                y,
                Step::Cell(column, y, &self.screen[(column, y)]),
                false,
            );
        }
        let fits = fitted(cell.symbol(), end - x);
        // An emoji drawn a character at a time spills past its columns.
        let spills = x.saturating_add(u16::try_from(apart(fits)).unwrap_or(u16::MAX));
        let step = if fits.len() == cell.symbol().len() {
            Step::Cell(x, y, cell)
        } else {
            let mut cut = cell.clone();
            cut.set_symbol(fits);
            Step::Made(x, y, self.made(cut))
        };
        self.send(x, y, step, true);
        (end, before.max(spills))
    }

    fn made(&mut self, cell: Cell) -> usize {
        self.made.push(cell);
        self.made.len() - 1
    }

    fn send(&mut self, x: u16, y: u16, step: Step<'a>, uncertain: bool) {
        if self.last == Some((x.wrapping_sub(1), y, true)) {
            self.steps.push(Step::Move);
        }
        self.steps.push(step);
        self.last = Some((x, y, uncertain));
    }
}

/// Columns past ratatui's a grapheme may take, at most: a terminal drawing
/// its characters apart may need more, and gets it cut to fit.
const MAX_EXTRA: u16 = 2;

/// Fills the columns a grapheme may take past ratatui's ([`spaced`]).
const NO_BREAK_SPACE: char = '\u{A0}';

/// Columns a terminal may draw `symbol` in, for a grapheme ratatui lays
/// out `laid` columns wide: as many as its characters drawn apart, by at
/// most [`MAX_EXTRA`] more. An emoji's as laid out: terminals that join an
/// emoji's characters draw it so, and what follows it is drawn again after
/// it, over what the others spill.
fn widest(symbol: &str, laid: u16) -> u16 {
    if !uncertain(symbol) || emoji(symbol) {
        return laid;
    }
    u16::try_from(apart(symbol))
        .unwrap_or(u16::MAX)
        .clamp(laid, laid.saturating_add(MAX_EXTRA))
}

/// Columns `symbol` takes drawn a character at a time ([`width_apart`]).
fn apart(symbol: &str) -> usize {
    symbol.chars().map(width_apart).sum()
}

/// Columns `c` adds drawn a character at a time: U+FE0F makes the one before
/// it two columns wide, as kitty, WezTerm and Ghostty draw it.
fn width_apart(c: char) -> usize {
    if c == '\u{FE0F}' {
        1
    } else {
        c.width().unwrap_or(0)
    }
}

/// Whether a grapheme is an emoji, or has one in it.
fn emoji(symbol: &str) -> bool {
    symbol.chars().any(|c| {
        matches!(c, '\u{FE0F}' | '\u{20E3}' | '\u{2190}'..='\u{2BFF}' | '\u{1F000}'..='\u{1FFFF}')
    })
}

/// `symbol` cut to what every terminal draws in `columns`: its characters
/// while, drawn apart, they fit, and always the first. Ghostty draws a
/// grapheme two columns wide once a character after the first has a width,
/// and one or two columns is never more than they take apart. An emoji
/// isn't cut: a part of one is another.
fn fitted(symbol: &str, columns: u16) -> &str {
    if emoji(symbol) {
        return symbol;
    }
    let mut used = 0;
    let end = symbol.char_indices().find_map(|(at, c)| {
        used += c.width().unwrap_or(0);
        (at > 0 && used > usize::from(columns)).then_some(at)
    });
    end.map_or(symbol, |end| &symbol[..end])
}

/// Whether ratatui draws `cell` as nothing.
fn blank(cell: &Cell) -> bool {
    matches!(cell.symbol(), " " | "\u{A0}") && cell.diff_option != CellDiffOption::Skip
}

/// `text` with a no-break space after each grapheme for every column a
/// terminal may draw it wider than ratatui lays it out ([`widest`]): text
/// laid out so has the columns it's drawn in free, and its width is what it
/// takes.
pub fn spaced(text: &str) -> Cow<'_, str> {
    let mut out = String::new();
    let mut copied = 0;
    for (end, extra) in extras(text) {
        out.push_str(&text[copied..end]);
        out.extend(std::iter::repeat_n(NO_BREAK_SPACE, extra));
        copied = end;
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

/// Columns `text` takes [`spaced`].
pub fn columns(text: &str) -> usize {
    text.width() + extras(text).map(|(_, extra)| extra).sum::<usize>()
}

/// Where in `text` [`spaced`] puts columns, and how many: after graphemes of
/// several characters only, since a lone one is as wide drawn apart.
fn extras(text: &str) -> impl Iterator<Item = (usize, usize)> + '_ {
    let plain = text.bytes().all(|b| b < 0xCC);
    (!plain)
        .then(|| text.grapheme_indices(true))
        .into_iter()
        .flatten()
        .filter(|(_, grapheme)| grapheme.chars().nth(1).is_some())
        .filter_map(|(at, grapheme)| {
            let laid = grapheme.cell_width().max(1);
            let extra = usize::from(widest(grapheme, laid) - laid);
            (extra > 0).then_some((at + grapheme.len(), extra))
        })
}

/// Copies `frame` into `kept`, all but pictures' codes, which are sent once
/// (kitty's holds the whole image) and are never room for a grapheme.
fn keep(kept: &mut Buffer, frame: &Buffer) {
    if kept.area != frame.area {
        *kept = Buffer::empty(frame.area);
    }
    for (kept, cell) in kept.content.iter_mut().zip(&frame.content) {
        if cell.symbol().starts_with('\x1b') {
            kept.reset();
            kept.set_diff_option(CellDiffOption::Skip);
        } else {
            kept.clone_from(cell);
        }
    }
}

/// Whether terminals may lay out a cell's text otherwise than ratatui: a
/// grapheme of several characters (Khmer's ក្នុ, ❤️, a flag), or a mark
/// that a change of style cut from the letter it joins. Not an image's
/// escape code or kitty's placeholders, which terminals that take them lay
/// out alike.
fn uncertain(symbol: &str) -> bool {
    if symbol.is_ascii() || symbol.starts_with(['\x1b', crate::images::PLACEHOLDER]) {
        return false;
    }
    let mut chars = symbol.chars();
    chars
        .next()
        .is_some_and(|first| chars.next().is_some() || joins(first))
}

/// Whether `c` belongs to the grapheme before it, as a vowel sign does.
fn joins(c: char) -> bool {
    use unicode_segmentation::UnicodeSegmentation;
    let mut both = [b'a'; 5];
    let len = 1 + c.encode_utf8(&mut both[1..]).len();
    std::str::from_utf8(&both[..len]).is_ok_and(|s| s.graphemes(true).nth(1).is_none())
}

#[cfg(test)]
mod tests {
    use ratatui::style::{Modifier, Style};
    use ratatui::text::{Line, Span};
    use unicode_segmentation::UnicodeSegmentation;

    use super::*;

    /// Asks for an emoji's colored, two-column look.
    const EMOJI_STYLE: char = '\u{FE0F}';

    /// How a terminal lays out the characters it's sent.
    #[derive(Clone, Copy)]
    enum Lays {
        /// Each character as wide as it is alone, a mark on the cell before
        /// it: tmux, xterm, Terminal.app.
        Characters,
        /// The same, but with U+FE0F making the character before it two
        /// columns wide: kitty, WezTerm, iTerm2.
        WideEmoji,
        /// A grapheme in one cell, as wide as its first character, or two
        /// once a character after it has a width of its own, or is U+FE0F:
        /// Ghostty (its `grapheme-width-method = unicode`).
        Graphemes,
    }

    /// A terminal's screen, from the bytes the backend wrote: cursor moves,
    /// clearing, colors (ignored) and text. Each cell holds what's drawn in
    /// it; the second column of a wide character holds nothing.
    struct Emulator {
        cells: Vec<String>,
        x: usize,
        lays: Lays,
    }

    impl Emulator {
        fn new(width: u16, lays: Lays) -> Self {
            Self {
                cells: vec![" ".into(); width.into()],
                x: 0,
                lays,
            }
        }

        fn put(&mut self, x: usize, text: String) {
            // Past the edge, a terminal without line wrap draws over its
            // last column.
            let last = self.cells.len() - 1;
            if x > last && text.is_empty() {
                return;
            }
            let x = x.min(last);
            // Writing over either half of a wide character clears the other.
            if self.cells[x].is_empty() {
                self.cells[x - 1] = " ".into();
            }
            if self.cells.get(x + 1).is_some_and(String::is_empty) {
                self.cells[x + 1] = " ".into();
            }
            self.cells[x] = text;
        }

        /// The cell before the cursor, where `c` would join the grapheme
        /// drawn in it.
        fn joined(&self, c: char) -> Option<usize> {
            let mut at = self.x.checked_sub(1)?;
            if self.cells[at].is_empty() {
                at = at.checked_sub(1)?;
            }
            let with = format!("{}{c}", self.cells[at]);
            (with.graphemes(true).count() == 1).then_some(at)
        }

        fn run(&mut self, bytes: &[u8]) {
            let text = std::str::from_utf8(bytes).unwrap();
            let mut chars = text.chars();
            while let Some(c) = chars.next() {
                if c == '\x1b' {
                    assert_eq!(chars.next(), Some('['), "only CSI sequences in {text:?}");
                    let mut params = String::new();
                    let end = loop {
                        let c = chars.next().unwrap();
                        if ('\x40'..='\x7e').contains(&c) {
                            break c;
                        }
                        params.push(c);
                    };
                    match end {
                        'H' => {
                            let (_, col) = params.split_once(';').unwrap();
                            self.x = col.parse::<usize>().unwrap() - 1;
                        }
                        'J' => self.cells.fill(" ".into()),
                        _ => {}
                    }
                    continue;
                }
                let width = c.width().unwrap_or(0);
                match self.lays {
                    Lays::Graphemes => {
                        if let Some(at) = self.joined(c) {
                            self.cells[at].push(c);
                            let wide = self.cells.get(at + 1).is_some_and(String::is_empty);
                            if (c == EMOJI_STYLE || width > 0) && !wide {
                                self.put(at + 1, String::new());
                                self.x = at + 2;
                            }
                            continue;
                        }
                    }
                    Lays::Characters | Lays::WideEmoji if width == 0 => {
                        let mut last = self.x - 1;
                        if self.cells[last].is_empty() {
                            last -= 1;
                        }
                        self.cells[last].push(c);
                        if c == EMOJI_STYLE && matches!(self.lays, Lays::WideEmoji) {
                            self.put(self.x, String::new());
                            self.x += 1;
                        }
                        continue;
                    }
                    Lays::Characters | Lays::WideEmoji => {}
                }
                self.put(self.x, c.into());
                for column in 1..width {
                    self.put(self.x + column, String::new());
                }
                self.x += width;
            }
        }
    }

    const WIDTH: u16 = 12;

    /// Draws `frames` one after the other on a terminal that lays text out as
    /// `lays` says, and returns what each of its cells shows then.
    fn frames<'a>(frames: impl IntoIterator<Item = Line<'a>>, lays: Lays) -> Vec<String> {
        use ratatui::{TerminalOptions, Viewport};
        let mut out = Vec::new();
        let viewport = Viewport::Fixed(Rect::new(0, 0, WIDTH, 1));
        let backend = Crossterm::new(&mut out);
        let mut terminal =
            ratatui::Terminal::with_options(backend, TerminalOptions { viewport }).unwrap();
        for line in frames {
            draw(&mut terminal, |frame| {
                frame.render_widget(line, frame.area())
            })
            .unwrap();
        }
        drop(terminal);
        let mut screen = Emulator::new(WIDTH, lays);
        screen.run(&out);
        screen.cells
    }

    /// A row's cells: these, then blanks.
    fn row(cells: &[&str]) -> Vec<String> {
        let mut row: Vec<String> = cells.iter().map(|&cell| cell.into()).collect();
        row.resize(WIDTH.into(), " ".into());
        row
    }

    #[test]
    fn reactions_drawn_over_other_text_land_in_their_columns_where_hearts_are_wide() {
        let reactions = ["abcdefghijkl", " ❤\u{fe0f} 1  ❤\u{fe0f} 2 "].map(Line::from);
        for lays in [Lays::WideEmoji, Lays::Graphemes] {
            assert_eq!(
                frames(reactions.clone(), lays),
                row(&[
                    " ",
                    "❤\u{fe0f}",
                    "",
                    " ",
                    "1",
                    " ",
                    " ",
                    "❤\u{fe0f}",
                    "",
                    " ",
                    "2"
                ])
            );
        }
    }

    #[test]
    fn reactions_drawn_over_other_text_land_in_their_columns_where_hearts_are_narrow() {
        let reactions = ["abcdefghijkl", " ❤\u{fe0f} 1  ❤\u{fe0f} 2 "].map(Line::from);
        assert_eq!(
            frames(reactions, Lays::Characters),
            row(&[
                " ",
                "❤\u{fe0f}",
                " ",
                " ",
                "1",
                " ",
                " ",
                "❤\u{fe0f}",
                " ",
                " ",
                "2"
            ])
        );
    }

    #[test]
    fn a_grapheme_drawn_narrower_than_laid_out_leaves_nothing_of_the_last_frame_behind() {
        // ratatui gives "នេះ" three columns, Ghostty two.
        let khmer = ["abcdefghijkl", "xនេះy"].map(Line::from);
        assert_eq!(
            frames(khmer.clone(), Lays::Graphemes),
            row(&["x", "នេះ", "", " ", "y"])
        );
        assert_eq!(
            frames(khmer, Lays::Characters),
            row(&["x", "ន", "េ", "ះ", "y"])
        );
    }

    #[test]
    fn a_grapheme_with_no_room_to_be_drawn_wider_is_cut_to_fit_rather_than_erased() {
        // ratatui gives "ក្នុ" one column and terminals two, the second of
        // which the letter after it takes: drawn over, Ghostty erased it.
        let khmer = ["abcdefghijkl", "xក្នុyz"].map(Line::from);
        for lays in [Lays::Characters, Lays::Graphemes] {
            assert_eq!(frames(khmer.clone(), lays), row(&["x", "ក្", "y", "z"]));
        }
    }

    #[test]
    fn a_grapheme_spaced_is_drawn_whole_in_the_columns_laid_out_for_it() {
        let spaced = spaced("xក្នុyz");
        assert_eq!(spaced, "xក្នុ\u{a0}yz");
        assert_eq!(columns("xក្នុyz"), 5);
        let khmer = [Line::from("abcdefghijkl"), Line::from(spaced.as_ref())];
        assert_eq!(
            frames(khmer.clone(), Lays::Characters),
            row(&["x", "ក្", "នុ", "y", "z"])
        );
        assert_eq!(
            frames(khmer, Lays::Graphemes),
            row(&["x", "ក្នុ", "", "y", "z"])
        );
    }

    #[test]
    fn a_grapheme_whose_room_is_taken_is_cut_and_one_given_room_is_drawn_whole() {
        let room = Line::from(spaced("xក្នុyz").into_owned());
        let taken = Line::from("xក្នុQyz");
        for lays in [Lays::Characters, Lays::Graphemes] {
            assert_eq!(
                frames([room.clone(), taken.clone()], lays),
                row(&["x", "ក្", "Q", "y", "z"])
            );
        }
        assert_eq!(
            frames([taken, room], Lays::Graphemes),
            row(&["x", "ក្នុ", "", "y", "z"])
        );
    }

    #[test]
    fn what_follows_a_grapheme_a_terminal_draws_wider_still_lands_in_its_column() {
        // A sender's U+FE0F after a letter: one column to ratatui, two to kitty.
        let crafted = ["abcdefghijkl", "xa\u{fe0f}yz"].map(Line::from);
        let cells = frames(crafted, Lays::WideEmoji);
        assert_eq!(cells[2..4], ["y", "z"]);
    }

    #[test]
    fn a_column_a_wide_character_covered_isnt_taken_for_it_once_its_gone() {
        // ratatui never sends the column コ covers: neither when it comes
        // nor when it moves left, leaving that column blank in its buffer.
        let frames_ = ["aコ", "コx", "b y"].map(Line::from);
        assert_eq!(frames(frames_, Lays::Characters), row(&["b", " ", "y"]));
    }

    #[test]
    fn a_frame_drawn_without_keeping_it_is_sent_as_ratatui_gives_it() {
        let mut next = Buffer::empty(Rect::new(0, 0, 6, 1));
        next.set_string(0, 0, "xក្នុyz", Style::new());
        let diff = Buffer::empty(next.area).diff(&next);
        let (mut ours, mut plain) = (Vec::new(), Vec::new());
        Crossterm::new(&mut ours)
            .draw(diff.clone().into_iter())
            .unwrap();
        CrosstermBackend::new(&mut plain)
            .draw(diff.into_iter())
            .unwrap();
        assert_eq!(ours, plain, "nothing left out");
    }

    #[test]
    fn a_blank_under_a_picture_isnt_room_for_the_grapheme_before_it() {
        let mut frame = Buffer::empty(Rect::new(0, 0, 4, 1));
        frame.set_string(0, 0, "xក្នុ", Style::new());
        // Pixels of sixel or iTerm2 pictures cover these, which ratatui never sends.
        for x in 2..4 {
            frame[(x, 0)].set_diff_option(CellDiffOption::Skip);
        }
        let mut screen = Buffer::empty(Rect::ZERO);
        keep(&mut screen, &frame);
        let (steps, _) = placed(&[(1, 0, &frame[(1, 0)])], &screen, &mut Vec::new());
        let columns: Vec<_> = (steps.iter())
            .filter_map(|step| match *step {
                Step::Cell(x, ..) | Step::Made(x, ..) => Some(x),
                Step::Move => None,
            })
            .collect();
        assert_eq!(columns, [1]);
    }

    #[test]
    fn whats_drawn_again_after_a_grapheme_leaves_a_picture_beside_it_alone() {
        let sent = |text: &str, over: u16| {
            let mut frame = Buffer::empty(Rect::new(0, 0, 6, 1));
            frame.set_string(0, 0, text, Style::new());
            for x in 3..6 {
                frame[(x, 0)].set_diff_option(CellDiffOption::Skip);
            }
            let mut screen = Buffer::empty(Rect::ZERO);
            keep(&mut screen, &frame);
            let mut drawn_over = vec![0; 6];
            drawn_over[1] = over;
            let (steps, _) = placed(&[(1, 0, &frame[(1, 0)])], &screen, &mut drawn_over);
            (steps.iter())
                .filter_map(|step| match *step {
                    Step::Cell(x, ..) | Step::Made(x, ..) => Some(x),
                    Step::Move => None,
                })
                .collect::<Vec<_>>()
        };
        // Drawn apart, 👍🏽 takes four columns.
        assert_eq!(sent("x👍🏽", 0), [2, 1]);
        assert_eq!(sent("xa", 5), [1, 2], "a cluster had taken them before");
    }

    #[test]
    fn what_a_grapheme_drew_over_is_drawn_again_once_it_goes() {
        let frames_ = ["Xក្នុ", "Al"].map(Line::from);
        assert_eq!(frames(frames_, Lays::Characters), row(&["A", "l"]));
    }

    #[test]
    fn an_emoji_drawn_a_character_at_a_time_leaves_what_follows_it_as_it_was() {
        let family = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
        let frames_ = [Line::from("x  yzQ"), Line::from(format!("x{family}yzQ"))];
        let first = "👨\u{200d}";
        for (lays, drawn) in [(Lays::Characters, first), (Lays::Graphemes, family)] {
            assert_eq!(
                frames(frames_.clone(), lays),
                row(&["x", drawn, "", "y", "z", "Q"])
            );
        }
    }

    #[test]
    fn a_chain_of_emoji_drawn_past_the_rows_end_leaves_the_row_as_it_was() {
        // A sender's: fifty men joined drawn a character at a time took a
        // hundred columns, over whatever was beside them.
        let chain = format!("{}👨", "👨\u{200d}".repeat(5));
        let frames_ = [
            Line::from("x  yzQRSTUV"),
            Line::from(format!("x{chain}yzQRSTUV")),
        ];
        assert_eq!(
            frames(frames_, Lays::Characters),
            row(&[
                "x",
                "👨\u{200d}",
                "",
                "y",
                "z",
                "Q",
                "R",
                "S",
                "T",
                "U",
                "V"
            ])
        );
    }

    #[test]
    fn a_blank_that_looks_otherwise_isnt_room_for_the_grapheme_before_it() {
        use ratatui::style::Color;
        let colored = Line::from(vec![
            Span::raw("xក្នុ"),
            Span::styled("\u{a0}", Style::new().bg(Color::Red)),
            Span::raw("yz"),
        ]);
        assert_eq!(
            frames([Line::from("abcdefghijkl"), colored], Lays::Characters),
            row(&["x", "ក្", "\u{a0}", "y", "z"])
        );
    }

    #[test]
    fn graphemes_are_spaced_by_what_their_characters_take_apart_but_emoji_never() {
        assert!(matches!(spaced("plain text"), Cow::Borrowed(_)));
        // "ឆ្នាំ" is two columns to ratatui, three apart; "នេះ" three both ways.
        assert_eq!(spaced("ឆ្នាំនេះ"), "ឆ្នាំ\u{a0}នេះ");
        for emoji in ["❤\u{fe0f}", "👨\u{200d}💻", "🇰🇭", "👍🏽"] {
            assert_eq!(spaced(emoji), emoji);
            assert_eq!(fitted(emoji, 1), emoji, "a part of one is another");
        }
    }

    #[test]
    fn a_grapheme_cut_keeps_its_characters_while_they_fit_apart() {
        assert_eq!(fitted("ក្នុ", 1), "ក្");
        assert_eq!(fitted("ក្នុ", 2), "ក្នុ");
        assert_eq!(fitted("ឆ្នាំ", 2), "ឆ្ន");
        assert_eq!(fitted("ា", 1), "ា", "the first always stays");
    }

    #[test]
    fn a_vowel_sign_a_style_cut_from_its_letter_joins_it_where_terminals_join_them() {
        let cut = Line::from(vec![
            Span::raw("xក"),
            Span::styled("ា", Modifier::BOLD),
            Span::raw("yz"),
        ]);
        let frames_cut = |lays| frames([Line::from("abcdefghijkl"), cut.clone()], lays);
        assert_eq!(frames_cut(Lays::Graphemes), row(&["x", "កា", "", "y", "z"]));
        assert_eq!(
            frames_cut(Lays::Characters),
            row(&["x", "ក", "ា", "y", "z"])
        );
    }

    #[test]
    fn an_images_code_is_neither_kept_nor_sent_again() {
        let mut frame = Buffer::empty(Rect::new(0, 0, 4, 1));
        frame[(1, 0)].set_symbol("ក្នុ");
        frame[(2, 0)]
            .set_symbol("\x1b_Ga=T;AAAA\x1b\\")
            .set_diff_option(CellDiffOption::ForcedWidth(1.try_into().unwrap()));
        let mut screen = Buffer::empty(Rect::ZERO);
        keep(&mut screen, &frame);
        assert_eq!(
            screen[(2, 0)].symbol(),
            " ",
            "kitty's holds the whole image"
        );
        let (steps, made) = placed(&[(1, 0, &frame[(1, 0)])], &screen, &mut Vec::new());
        assert_eq!(steps, [Step::Made(1, 0, 0)], "the image's isn't room");
        assert_eq!(made[0].symbol(), "ក្");
    }

    #[test]
    fn quitting_once_the_terminal_is_gone_has_nothing_to_complain_about() {
        /// A closed window's.
        struct Gone;
        impl Write for Gone {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }
        let mut backend = Crossterm::new(Gone);
        assert!(backend.hide_cursor().is_err(), "other codes still say so");
        // What ratatui's terminal does as it's dropped, printing an error,
        // which panics with nowhere to print it.
        assert!(backend.show_cursor().is_ok());
    }

    #[test]
    fn wide_characters_without_the_emoji_mark_are_drawn_as_ratatui_orders_them() {
        let prev = Buffer::with_lines(["abcdefg"]);
        let next = Buffer::with_lines(["a👍コ😀"]);
        let diff = prev.diff(&next);
        let (steps, _) = placed(&diff, &next, &mut Vec::new());
        let expected: Vec<_> = diff
            .iter()
            .map(|&(x, y, cell)| Step::Cell(x, y, cell))
            .collect();
        assert_eq!(steps, expected);
    }

    #[test]
    fn only_the_columns_behind_the_emoji_go_before_it() {
        let prev = Buffer::with_lines(["abcdef"]);
        let next = Buffer::with_lines(["❤\u{fe0f}xyz "]);
        let diff = prev.diff(&next);
        let (steps, made) = placed(&diff, &next, &mut Vec::new());
        let order: Vec<_> = (steps.iter())
            .map(|step| match *step {
                Step::Cell(x, _, cell) => (x, cell.symbol()),
                Step::Made(x, _, index) => (x, made[index].symbol()),
                Step::Move => (u16::MAX, "move"),
            })
            .collect();
        let expected = [
            (1, " "),
            (0, "❤\u{fe0f}"),
            (2, "x"),
            (3, "y"),
            (4, "z"),
            (5, " "),
        ];
        assert_eq!(order, expected);
    }

    #[cfg(unix)]
    #[test]
    fn what_a_library_prints_while_the_screen_is_up_goes_nowhere_then_shows_again() {
        use std::io::Read;
        use std::os::fd::AsRawFd;

        let (mut read, write) = std::io::pipe().unwrap();
        let fd = write.as_raw_fd();
        // SAFETY: writes these bytes to `fd`, wherever it goes by then.
        let say = |text: &str| unsafe { libc::write(fd, text.as_ptr().cast(), text.len()) };
        let kept = AtomicI32::new(-1);
        silence(fd, &kept);
        silence(fd, &kept);
        say("ICU4X data error: No segmentation model for complex script: Khmer\n");
        give_back(fd, &kept);
        say("tuigram crashed: ");
        give_back(fd, &kept);
        say("why");
        drop(write);
        let mut heard = String::new();
        read.read_to_string(&mut heard).unwrap();
        assert_eq!(heard, "tuigram crashed: why");
    }

    #[cfg(unix)]
    #[test]
    fn stderr_given_back_while_a_sound_device_opens_stays_given_back() {
        use std::io::Read;
        use std::os::fd::AsRawFd;

        let (mut read, write) = std::io::pipe().unwrap();
        let fd = write.as_raw_fd();
        // SAFETY: writes these bytes to `fd`, wherever it goes by then.
        let say = |text: &str| unsafe { libc::write(fd, text.as_ptr().cast(), text.len()) };
        let kept = AtomicI32::new(-1);
        quietly_on(fd, &kept, || say("ALSA lib pcm.c: Unknown PCM\n"));
        silence(fd, &kept);
        // A panic, or quitting, while a voice message opens the device.
        quietly_on(fd, &kept, || give_back(fd, &kept));
        say("tuigram crashed: why");
        drop(write);
        let mut heard = String::new();
        read.read_to_string(&mut heard).unwrap();
        assert_eq!(heard, "tuigram crashed: why");
    }
}
