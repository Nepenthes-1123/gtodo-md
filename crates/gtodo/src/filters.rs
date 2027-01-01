//! 名前を付けて保存した検索条件 (`filters.toml`)。CLI の `gtodo filter`・`gtodo list --filter` と TUI で共有する。
//!
//! 条件の書き方は検索と同じ (core の `search`)。並びを利用者が決められるよう、表の配列 (`[[filter]]`) で書く。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use chrono::NaiveDate;
use gtodo_core::atomic;
use gtodo_core::lock::Lock;
use gtodo_core::search::Query;
use gtodo_core::store;
use serde::Serialize;

/// 保存のときにほかの保存を待つ時間。
const LOCK_WAIT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Filter {
    pub name: String,
    pub query: String,
}

impl Filter {
    /// 条件を読む。書き誤りは使うときに知らせる (1 つの誤りで、ほかの条件まで使えなくしないため)。
    pub fn parse(&self, today: NaiveDate) -> Result<Query> {
        Query::parse(&self.query, false, today).with_context(|| format!("filter {:?}", self.name))
    }
}

/// `path` の条件を、書かれた順に読む。ファイルが無ければ空。
pub fn load(path: &Path, warn: &mut impl FnMut(String)) -> Result<Vec<Filter>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => bail!("failed to read {}: {e}", path.display()),
    };
    let (filters, warnings) = parse(&text).map_err(|e| anyhow!("invalid {}: {e}", path.display()))?;
    for w in warnings {
        warn(format!("{}: {w}", path.display()));
    }
    Ok(filters)
}

fn parse(text: &str) -> Result<(Vec<Filter>, Vec<String>), String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut filters: Vec<Filter> = Vec::new();
    let mut warnings = Vec::new();
    for (key, value) in &table {
        // 知らない項目は警告して無視する (tui.toml と同じ)。
        if key != "filter" {
            warnings.push(format!("unknown key {key:?} is ignored"));
            continue;
        }
        let form = || "write each filter as [[filter]] with name and query".to_string();
        for item in value.as_array().ok_or_else(form)? {
            let item = item.as_table().ok_or_else(form)?;
            let text = |key: &str| item.get(key).and_then(toml::Value::as_str).ok_or_else(form);
            let name = check_name(text("name")?)?;
            if filters.iter().any(|f| f.name == name) {
                return Err(format!("the filter {name:?} is defined twice"));
            }
            for key in item.keys().filter(|k| !matches!(k.as_str(), "name" | "query")) {
                warnings.push(format!("unknown key {key:?} in the filter {name:?} is ignored"));
            }
            filters.push(Filter {
                name,
                query: text("query")?.to_string(),
            });
        }
    }
    Ok((filters, warnings))
}

fn check_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err("a filter needs a name on one line".into());
    }
    Ok(name.to_string())
}

pub fn find(filters: &[Filter], name: &str) -> Result<Filter> {
    if let Some(filter) = filters.iter().find(|f| f.name == name.trim()) {
        return Ok(filter.clone());
    }
    if filters.is_empty() {
        bail!("no filter named {name:?}; no filters are saved (gtodo filter save NAME TERM...)");
    }
    let names: Vec<&str> = filters.iter().map(|f| f.name.as_str()).collect();
    bail!("no filter named {name:?} (saved filters: {})", names.join(", "));
}

/// 条件を `path` の末尾に足す。利用者が書いたコメントや並びを残すため、ファイル全体は書き直さない。
/// 同じ名前があれば書かない (直すのはファイルで行う)。
pub fn save(path: &Path, name: &str, query: &str, today: NaiveDate) -> Result<Filter> {
    let filter = Filter {
        name: check_name(name).map_err(|e| anyhow!(e))?,
        query: query.split_whitespace().collect::<Vec<_>>().join(" "),
    };
    if filter.query.is_empty() {
        bail!("the filter has no conditions");
    }
    // `--filter -foo` はオプションとして読まれ、使えない。
    if filter.name.starts_with('-') {
        bail!("a filter name cannot start with -");
    }
    filter.parse(today)?;

    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("failed to create {}", dir.display()))?;
    }
    // 同時に保存したときに、互いの条件を消さないように。別のリンクから同じファイルを指していても排他できるよう、
    // ロックは実体の隣に取る。
    let real = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let lock = Lock::acquire(real.parent().unwrap_or(Path::new(".")), LOCK_WAIT)?;
    let result = append(path, &filter);
    // 解放に失敗しても、保存は済んでいる (残ったロックは古くなれば取り直される)。
    let _ = lock.release();
    result.map(|()| filter)
}

fn append(path: &Path, filter: &Filter) -> Result<()> {
    let raw = store::read_raw(path)?;
    let mut text = String::from_utf8(raw.bytes).with_context(|| format!("{} is not valid UTF-8", path.display()))?;
    let (filters, _) = parse(&text).map_err(|e| anyhow!("invalid {}: {e}", path.display()))?;
    if filters.iter().any(|f| f.name == filter.name) {
        bail!(
            "the filter {:?} already exists; edit {} to change it",
            filter.name,
            path.display()
        );
    }
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    if !text.is_empty() {
        if !text.ends_with('\n') {
            text.push_str(nl);
        }
        text.push_str(nl);
    }
    let quoted = |s: &str| toml::Value::String(s.to_string()).to_string();
    text.push_str(&format!(
        "[[filter]]{nl}name = {}{nl}query = {}{nl}",
        quoted(&filter.name),
        quoted(&filter.query)
    ));
    // 末尾に足すだけでは書けない形 (`filter = [...]` など) のファイルを壊さない。
    match parse(&text) {
        Ok((after, _)) if after.last() == Some(filter) => {}
        _ => bail!(
            "cannot add a [[filter]] to the end of {}; add it by hand",
            path.display()
        ),
    }
    atomic::write_bytes(path, text.as_bytes(), raw.stamp.as_ref())?;
    Ok(())
}

/// `filters.toml` の場所を決められないとき (ホームディレクトリが分からないなど) のエラー。
pub fn require(path: Option<PathBuf>) -> Result<PathBuf> {
    path.context("cannot decide where filters.toml is (set GTODO_CONFIG)")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 2, 3).unwrap()
    }

    #[test]
    fn filters_keep_their_order_and_unknown_keys_are_warned() {
        let (filters, warnings) = parse(
            "x = 1\n[[filter]]\nname = \"b\"\nquery = \"@home\"\ncolor = \"red\"\n[[filter]]\nname = \"a\"\nquery = \"+p\"\n",
        )
        .unwrap();
        assert_eq!(filters.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["b", "a"]);
        assert_eq!(
            warnings,
            [
                "unknown key \"color\" in the filter \"b\" is ignored",
                "unknown key \"x\" is ignored"
            ]
        );
        for bad in [
            "filter = 1",
            "[filter]\nname = \"a\"\nquery = \"b\"",
            "[[filter]]\nname = \"a\"",
            "[[filter]]\nname = \" \"\nquery = \"b\"",
            "[[filter]]\nname = \"a\"\nquery = \"b\"\n[[filter]]\nname = \"a\"\nquery = \"c\"",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn saving_appends_and_keeps_what_the_user_wrote() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new").join("filters.toml");
        save(&path, " 在宅 ", "@home,@phone   in:next", today()).unwrap();
        fs::write(
            &path,
            format!("# メモ\n{}", fs::read_to_string(&path).unwrap().trim_end()),
        )
        .unwrap();
        save(&path, "a \"b\" \\", "-@office", today()).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            text.starts_with("# メモ\n[[filter]]\nname = \"在宅\"\nquery = \"@home,@phone in:next\"\n\n[[filter]]\n"),
            "{text}"
        );
        let filters = load(&path, &mut |w| panic!("{w}")).unwrap();
        assert_eq!(find(&filters, "a \"b\" \\").unwrap().query, "-@office");

        for (name, query) in [
            ("在宅", "@home"),
            ("", "@home"),
            ("x", " "),
            ("x", "due:soon"),
            ("-x", "@home"),
        ] {
            assert!(save(&path, name, query, today()).is_err(), "{name:?} {query:?}");
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), text);

        // 末尾に足せない形のファイルは書き換えない。
        fs::write(&path, "filter = []\n").unwrap();
        assert!(save(&path, "x", "@home", today()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "filter = []\n");
    }
}
