//! TUI (`gtodo tui`、引数なしの `gtodo`)。

mod app;
mod calendar;
mod complete;
mod draw;
mod editor;
mod form;
mod input;
mod kanban;
mod keymap;
mod markdown;
mod projects;
pub(crate) mod queue;
mod search;
mod templates;

#[cfg(test)]
mod tests;

use std::fs;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use chrono::Local;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event, KeyEventKind,
    MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode};

use self::app::App;
use self::draw::Theme;
use self::keymap::Keymap;

/// ファイルの変更と日付の変更を確かめる間隔。
const TICK: Duration = Duration::from_secs(1);

/// `warnings` は data_dir を決めるまでに出た警告。画面に出す (標準エラーに書くと画面が崩れるため)。
/// `keys` は `tui.toml` のパス (決められなければ `None`)。
/// `filters` は `filters.toml` のパス (同じく)。
pub fn run(data_dir: PathBuf, warnings: Vec<String>, keys: Option<PathBuf>, filters: Option<PathBuf>) -> Result<()> {
    let mut warnings = warnings;
    // 端末を確かめる前に読む。書き方の誤りは、どこから実行しても知らせる。
    let (keymap, mut mouse) = match keys {
        Some(path) => load_keymap(&path, &mut warnings)?,
        None => (Keymap::default(), true),
    };
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        bail!("the TUI needs a terminal; use the subcommands (see gtodo --help) from scripts");
    }
    // 端末を切り替える前に開く。開けないときのエラーを普通に表示するため。
    let clock = Box::new(|| Local::now().date_naive());
    let mut app = App::new(data_dir, clock, keymap, warnings)?;
    app.set_filters_path(filters);
    let theme = Theme::from_env();

    let mut terminal = ratatui::try_init()?;
    // 貼り付けた改行で入力欄が確定しないよう、貼り付けを 1 つの入力として受け取る。
    let _ = execute!(io::stdout(), EnableBracketedPaste);
    if mouse {
        match execute!(io::stdout(), EnableMouseCapture) {
            Ok(()) => {
                // ratatui が入れたフックは端末を戻すが、マウスの報告は止めない。止めないと、終了した後の
                // シェルにマウスを動かしたときのコードが入る。
                let restore = std::panic::take_hook();
                std::panic::set_hook(Box::new(move |info| {
                    let _ = execute!(io::stdout(), DisableMouseCapture);
                    restore(info);
                }));
            }
            // キーだけでも使えるので、止めずに知らせる。
            Err(e) => {
                app.warn(format!("the mouse is not used: failed to turn on mouse reporting: {e}"));
                mouse = false;
            }
        }
    }
    let result = event_loop(&mut terminal, &mut app, theme, mouse);
    if mouse {
        let _ = execute!(io::stdout(), DisableMouseCapture);
    }
    let _ = execute!(io::stdout(), DisableBracketedPaste);
    let restored = ratatui::try_restore();
    // 画面の知らせは消えるので、書き戻せなかった編集のコピーは端末を戻してからもう一度知らせる。
    for copy in app.finish() {
        eprintln!("gtodo: an edited copy that was not saved is kept at {}", copy.display());
    }
    restored?;
    result
}

/// `tui.toml` を読み、キーとマウスを使うかを返す。無ければ既定のキーで、マウスを使う。
/// 書き方の誤りは、どこが誤りかを添えてエラーにする。
fn load_keymap(path: &Path, warnings: &mut Vec<String>) -> Result<(Keymap, bool)> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Keymap::default(), true)),
        Err(e) => bail!("failed to read {}: {e}", path.display()),
    };
    let loaded = Keymap::from_toml(&text).map_err(|e| anyhow!("invalid {}: {e}", path.display()))?;
    warnings.extend(loaded.warnings.into_iter().map(|w| format!("{}: {w}", path.display())));
    Ok((loaded.keymap, loaded.mouse))
}

fn event_loop(terminal: &mut DefaultTerminal, app: &mut App, theme: Theme, mouse: bool) -> Result<()> {
    let mut next_tick = Instant::now() + TICK;
    let mut redraw = true;
    loop {
        if redraw {
            terminal.draw(|frame| draw::draw(frame, app, theme))?;
        }
        if app.should_quit() {
            return Ok(());
        }
        redraw = true;
        // 入力が無い間は次の確認まで眠る。
        if event::poll(next_tick.saturating_duration_since(Instant::now()))? {
            match event::read()? {
                // Windows は離したときにも送ってくる。
                Event::Key(key) if key.kind != KeyEventKind::Release => app.handle_key(key),
                Event::Paste(text) => app.handle_paste(&text),
                // ポインタを動かすだけでも続けて届くので、そのたびには描き直さない。マウスを切っていても
                // 届くことがある (Windows の raw mode はコンソールのマウス入力を止めない) ので、それも捨てる。
                Event::Mouse(m) if !mouse || m.kind == MouseEventKind::Moved => redraw = false,
                Event::Mouse(m) => app.handle_mouse(m, Instant::now()),
                _ => {}
            }
        }
        if app.editor_requested() {
            hand_over_to_editor(terminal, app, mouse)?;
            next_tick = Instant::now() + TICK;
            redraw = true;
        }
        if Instant::now() >= next_tick {
            app.tick();
            next_tick = Instant::now() + TICK;
            redraw = true;
        }
    }
}

/// 端末をエディタに明け渡し、閉じたら取り戻す。マウスの報告も止める (エディタにコードが入らないように)。
fn hand_over_to_editor(terminal: &mut DefaultTerminal, app: &mut App, mouse: bool) -> Result<()> {
    terminal.show_cursor()?;
    if mouse {
        execute!(io::stdout(), DisableMouseCapture)?;
    }
    execute!(io::stdout(), DisableBracketedPaste, LeaveAlternateScreen)?;
    disable_raw_mode()?;
    app.run_editor();
    enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen, EnableBracketedPaste)?;
    if mouse {
        execute!(io::stdout(), EnableMouseCapture)?;
    }
    // エディタが書いた画面の内容は ratatui の知らないものなので、全部描き直させる。
    terminal.clear()?;
    Ok(())
}
