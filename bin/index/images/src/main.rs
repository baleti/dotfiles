//! images: live photo search picker (mod+v-style list) over the CLIP + face
//! indexes. The query engine runs in ~/.cache/indexes/photos/search_server.py
//! (127.0.0.1:8765, keeps models loaded); this window is only the UI.
//!
//! Opens on the newest photos. Typing narrows the list as you type (debounced).
//! Syntax: /face <name>   /clip brick   /face <name> /clip brick   or bare words.
//! Keys: type to search, Up/Down or Ctrl+j/k move, PgUp/PgDn jump, Enter opens
//! (photo is fetched from gdrive to /tmp and opened), Esc closes.

use eframe::egui::{self, Color32, FontData, FontDefinitions, FontFamily, Key, Margin, RichText, Stroke, TextureHandle};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Read from ~/.config/indexes/photos.json (IMAGES_CONFIG overrides), so no paths are compiled in.
#[path = "../../../../.config/dsl/group.rs"]
mod group;

struct Cfg { server: String, python: String, scheme: String, mount_root: String, data_dir: String }
fn cfg() -> &'static Cfg {
    static C: std::sync::OnceLock<Cfg> = std::sync::OnceLock::new();
    C.get_or_init(load_cfg)
}

fn load_cfg() -> Cfg {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
    let path = std::env::var("IMAGES_CONFIG").unwrap_or(format!("{home}/.config/indexes/photos.json"));
    let v: serde_json::Value = std::fs::read_to_string(&path).ok()
        .and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(serde_json::Value::Null);
    let expand = |k: &str| {
        v.get(k).and_then(|x| x.as_str()).unwrap_or("")
            .replace("~", &home)
    };
    let port = v.pointer("/server/port").and_then(|x| x.as_u64()).unwrap_or(8765);
    let host = v.pointer("/server/host").and_then(|x| x.as_str()).unwrap_or("127.0.0.1").to_string();
    Cfg {
        server: format!("http://{host}:{port}"),
        python: expand("python"),
        scheme: expand("scheme_file"),
        mount_root: expand("mount_root"),
        data_dir: expand("data_dir"),
    }
}
const FONT_BOLD: &str = "/usr/share/fonts/TTF/JetBrainsMono-Bold.ttf";
const FONT: &str = "/usr/share/fonts/TTF/JetBrainsMono-Regular.ttf";
/// rows fetched per request; the list only asks for the pages that are on screen
const PAGE: usize = 200;
const GRID_ZOOM: f32 = 220.0;

/// A tab's finished results (see `App::snap_save`). If the catalog changed since, the usual live refresh re-runs the
/// query in place once the tab is shown again.
struct TabSnap {
    query: String,
    req_q: String,
    req_sort: String,
    req_desc: bool,
    total: usize,
    server_total: usize,
    pages: HashMap<usize, Vec<Hit>>,
    stats: Option<Stats>,
    status: String,
    selected: usize,
    list_off: f32,
    ver: u64,
}

#[derive(Deserialize, Clone)]
struct Hit {
    remote: String,
    score: Option<f32>,
    thumb: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    mtime: Option<String>,
    /// page count (local PDFs)
    #[serde(default)]
    pages: Option<u32>,
    /// path on the Windows PC for files that live there (server-side mapping)
    #[serde(default)]
    winpath: Option<String>,
    /// document attributes for the columns added with /at (owner, project, status ...), by column name
    #[serde(default)]
    attrs: HashMap<String, String>,
}

/// 1997930 -> "1,997,930"
fn group_digits(n: usize) -> String {
    let d = n.to_string();
    let mut out = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i) % 3 == 0 { out.push(','); }
        out.push(c);
    }
    out
}

fn human_size(b: u64) -> String {
    const U: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let (mut v, mut i) = (b as f64, 0);
    while v >= 1024.0 && i < U.len() - 1 { v /= 1024.0; i += 1; }
    if i == 0 { format!("{b} B") } else { format!("{v:.1} {}", U[i]) }
}

/// "2015-06-05T20:49:06.000Z" -> "2015-06-05 20:49"
fn short_time(t: &str) -> String {
    t.replace('T', " ").chars().take(16).collect()
}


/// A local, regular file the picker may trash: under $HOME, outside the gdrive mount,
/// not a directory, not a symlink. Remote results (gdrive-crypt:...) are never eligible.
fn trashable(remote: &str) -> Option<(PathBuf, u64)> {
    if !remote.starts_with('/') { return None; }
    let home = PathBuf::from(std::env::var("HOME").ok()?);
    let p = PathBuf::from(remote);
    if !p.starts_with(&home) { return None; }
    if p.starts_with(PathBuf::from(&cfg().mount_root)) { return None; }
    let md = std::fs::symlink_metadata(&p).ok()?;
    if !md.is_file() { return None; }
    Some((p, md.len()))
}

fn human(b: u64) -> String { human_size(b) }


fn sort_path() -> PathBuf {
    PathBuf::from(&cfg().data_dir).join("search-files-sort.json")
}

/// Column proportions from the last session (defaults when missing or invalid).
fn load_cols() -> [f32; 5] {
    let v: serde_json::Value = std::fs::read_to_string(sort_path()).ok()
        .and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(serde_json::Value::Null);
    let mut out = DEFAULT_COLS;
    if let Some(arr) = v.get("cols").and_then(|x| x.as_array()) {
        if arr.len() == 5 {
            let vals: Vec<f32> = arr.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect();
            let sum: f32 = vals.iter().sum();
            if vals.len() == 5 && sum > 0.0 && vals.iter().all(|v| *v >= MIN_FRAC * 0.5) {
                for i in 0..5 { out[i] = vals[i] / sum; }
            }
        }
    }
    out
}

/// Search-box history file (one query per line), in the picker's data directory.
fn history_path() -> PathBuf {
    PathBuf::from(&cfg().data_dir).join("search-files-history.txt")
}

extern "C" { fn flock(fd: i32, op: i32) -> i32; }

/// Holds an exclusive lock on the history file's lock file until dropped, so windows (processes) never interleave
/// their read-merge-write of the shared history.
struct HistoryLock(Option<std::fs::File>);
impl HistoryLock {
    fn acquire() -> HistoryLock {
        use std::os::fd::AsRawFd;
        let _ = std::fs::create_dir_all(&cfg().data_dir);
        let f = std::fs::OpenOptions::new().create(true).write(true).open(history_path().with_extension("txt.lock")).ok();
        if let Some(f) = &f { unsafe { flock(f.as_raw_fd(), 2); } }   // LOCK_EX
        HistoryLock(f)
    }
}

fn file_mtime(p: &Path) -> Option<std::time::SystemTime> { std::fs::metadata(p).and_then(|m| m.modified()).ok() }

fn load_history() -> Vec<String> {
    std::fs::read_to_string(history_path())
        .map(|t| t.lines().map(|l| l.to_string()).filter(|l| !l.is_empty()).collect())
        .unwrap_or_default()
}

/// Collapse whitespace runs to single spaces (shell HIST_REDUCE_BLANKS).

fn normalize_query(q: &str) -> String {
    tokenize(q).join(" ")
}

/// Case-insensitive subsequence match (fzf-style fuzzy filter for the history popup).
fn fuzzy_match(hay: &str, needle: &str) -> bool {
    let mut it = hay.chars().flat_map(|c| c.to_lowercase());
    needle.chars().flat_map(|c| c.to_lowercase()).all(|n| it.any(|h| h == n))
}

/// Shortens `text` to fit `width` px in `font`, ending with an ellipsis when it had to be cut.
/// Plain words of a query (tags and the value after a tag are skipped), lowercased for matching.
/// Splits on whitespace, except inside double quotes (even mid-token, as in `name:"a b"`): a quoted
/// run is one entry. Quotes stay in the token; an unterminated quote runs to the end.
fn tokenize(q: &str) -> Vec<String> {
    let (mut out, mut cur, mut inq) = (Vec::new(), String::new(), false);
    for ch in q.chars() {
        if ch == '"' { inq = !inq; cur.push(ch); }
        else if ch.is_whitespace() && !inq {
            if !cur.is_empty() { out.push(std::mem::take(&mut cur)); }
        } else { cur.push(ch); }
    }
    if !cur.is_empty() { out.push(cur); }
    out
}

fn query_terms(q: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut skip_value = false;
    // bare `/s` / `/g`: the keys token (and a `/s` direction word after it) are not words to look for either (2026-11-21):
    // 2 = expecting the keys of /s, 1 = the keys of /g, 3 = an optional /s direction word
    let mut keys_state = 0u8;
    for tok in tokenize(q) {
        let tok = tok.as_str();
        let keys_tok = !skip_value && !tok.is_empty() && !tok.starts_with(|c| c == '!' || c == '"' || c == '/');
        let consumed = match keys_state {
            1 | 2 if keys_tok => { keys_state = if keys_state == 2 { 3 } else { 0 }; true }
            3 if keys_tok && sort_direction(tok).is_some() => { keys_state = 0; true }
            _ => { keys_state = 0; false }
        };
        if consumed { continue; }
        if tok == "/fts" || tok == "/full-text-search" || tok == "/chroma" || tok == "/semantic"
            || tok.starts_with("/show-") || tok.starts_with("/hide-") { continue; }
        // a negated term ("!word", "!//tag value") is something the results must NOT have: nothing to highlight
        if let Some(neg) = tok.strip_prefix('!') {
            if neg.starts_with("//") || neg == "/clip" || neg == "/face" { skip_value = true; }
            continue;
        }
        // /s and /g chains are view commands, not words to look for
        if ["/s/", "/sort/", "/g/", "/group/"].iter().any(|p| tok.starts_with(p)) { continue; }
        if tok == "/clip" || tok == "/face" || tok.starts_with("//") { skip_value = true; continue; }
        if skip_value { skip_value = false; continue; }
        if matches!(tok, "/s" | "/sort") { keys_state = 2; continue; }
        if matches!(tok, "/g" | "/group") { keys_state = 1; continue; }
        let t = tok.replace('"', "").to_ascii_lowercase();
        // an unquoted `a||b` is two alternatives (query-dsl.md "Alternatives"): highlight each
        if !tok.starts_with('"') && t.contains("||") {
            out.extend(t.split("||").filter(|x| !x.is_empty()).map(str::to_string));
        } else if !t.is_empty() { out.push(t); }
    }
    out
}

/// The text with every case-insensitive occurrence of a term drawn on a highlight background.
/// Byte ranges of the recognised /commands in a query box (query-dsl.md "Syntax highlighting"):
/// the images picker's verbs, `/verb/via`, and `//tag`. Quoted runs, a `//tag`'s value and
/// anything else that merely starts with `/` (a path such as /mnt/x) are not commands.
fn command_spans(q: &str) -> Vec<(usize, usize)> {
    const VERBS: [&str; 27] = ["at", "add-type", "rt", "remove-type", "ft", "filter-type", "fts", "full-text-search", "chroma", "semantic", "clip", "face", "s", "sort", "g", "group",
        "dotfiles", "show-backup", "hide-backup", "show-backup-restic", "hide-backup-restic",
        "show-backup-btrfs", "hide-backup-btrfs", "show-fts-rvt", "hide-fts-rvt", "show-fts-dwg", "hide-fts-dwg"];
    const TAGS: [&str; 7] = ["name", "path", "size", "dm", "mime", "ext", "file"];
    let b = q.as_bytes();
    let (mut i, mut out, mut owns_value) = (0, Vec::new(), false);
    while i < b.len() {
        if b[i] == b' ' { i += 1; continue; }
        let mut start = i;
        if b[i] == b'!' { i += 1; start = i; }
        if i < b.len() && b[i] == b'"' {
            i = q[i + 1..].find('"').map_or(b.len(), |e| i + 1 + e + 1);
            owns_value = false;
            continue;
        }
        while i < b.len() && b[i] != b' ' { i += 1; }
        let tok = &q[start..i];
        if owns_value { owns_value = false; continue; }
        if let Some(rest) = tok.strip_prefix("//") {
            let name = rest.split('/').next().unwrap_or("");
            if TAGS.contains(&name) { out.push((start, i)); owns_value = true; }
        } else if let Some(rest) = tok.strip_prefix('/') {
            let name = rest.split('/').next().unwrap_or("");
            if VERBS.contains(&name) { out.push((start, i)); }
        }
    }
    out
}

/// The query box's text with each recognised command in the accent colour and bold.
fn query_job(q: &str, font: &egui::FontId, bold: &egui::FontFamily, pal: &Palette) -> egui::text::LayoutJob {
    let plain = egui::TextFormat::simple(font.clone(), pal.text);
    let cmd = egui::TextFormat::simple(egui::FontId::new(font.size, bold.clone()), pal.accent);
    let mut job = egui::text::LayoutJob::default();
    let mut pos = 0;
    for (s, e) in command_spans(q) {
        job.append(&q[pos..s], 0.0, plain.clone());
        job.append(&q[s..e], 0.0, cmd.clone());
        pos = e;
    }
    job.append(&q[pos..], 0.0, plain);
    job
}

fn name_job(text: &str, terms: &[String], font: &egui::FontId, color: Color32) -> egui::text::LayoutJob {
    let lower = text.to_ascii_lowercase();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for t in terms.iter().filter(|t| !t.is_empty()) {
        let mut from = 0;
        while let Some(i) = lower[from..].find(t.as_str()) {
            let s = from + i;
            ranges.push((s, s + t.len()));
            from = s + t.len();
        }
    }
    ranges.sort();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in ranges {
        match merged.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => merged.push((s, e)),
        }
    }
    let mut job = egui::text::LayoutJob::default();
    let plain = egui::TextFormat::simple(font.clone(), color);
    // matched parts use the bold face (same advance width, so columns stay aligned)
    let hl = egui::TextFormat::simple(egui::FontId::new(font.size, FontFamily::Name("bold".into())), color);
    let mut pos = 0;
    for (s, e) in merged {
        job.append(&text[pos..s], 0.0, plain.clone());
        job.append(&text[s..e], 0.0, hl.clone());
        pos = e;
    }
    job.append(&text[pos..], 0.0, plain);
    job
}

fn fit_text(ui: &egui::Ui, text: &str, font: &egui::FontId, width: f32) -> String {
    let measure = |t: &str| ui.painter().layout_no_wrap(t.to_string(), font.clone(), egui::Color32::WHITE).size().x;
    if measure(text) <= width {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    // binary search for the longest prefix that still fits with the ellipsis
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let cand: String = chars[..mid].iter().collect::<String>() + "…";
        if measure(&cand) <= width { lo = mid; } else { hi = mid - 1; }
    }
    chars[..lo].iter().collect::<String>() + "…"
}

/// Counts and consumes every queued press of `key` with `mods` this frame (repeats included).
/// Focus guard for keys the query text field also owns (caret movement): they count as result navigation
/// only when the results list has focus.
fn list_only(list_focused: bool, pressed: bool) -> bool {
    list_focused && pressed
}

/// Flat, rounded, "modern" widgets: borderless soft-filled buttons that tint toward the accent on hover,
/// roomier padding, rounded inputs and menus. Applies to every button/menu/popup/dialog in the app.
fn apply_modern_style(st: &mut egui::Style, pal: &Palette) {
    let r = egui::CornerRadius::same(8);
    let fill = pal.text.gamma_multiply(0.09);
    let w = &mut st.visuals.widgets;
    w.noninteractive.corner_radius = r;
    w.inactive.corner_radius = r;
    w.hovered.corner_radius = r;
    w.active.corner_radius = r;
    w.open.corner_radius = r;
    w.inactive.weak_bg_fill = fill;
    w.inactive.bg_stroke = Stroke::NONE;
    w.hovered.weak_bg_fill = pal.accent.gamma_multiply(0.22);
    w.hovered.bg_stroke = Stroke::new(1.0, pal.accent.gamma_multiply(0.6));
    w.hovered.expansion = 0.0;
    w.active.weak_bg_fill = pal.accent.gamma_multiply(0.38);
    w.active.bg_stroke = Stroke::new(1.0, pal.accent);
    w.active.expansion = 0.0;
    w.open.weak_bg_fill = pal.accent.gamma_multiply(0.16);
    w.open.bg_stroke = Stroke::NONE;
    st.visuals.window_corner_radius = egui::CornerRadius::same(12);
    st.visuals.menu_corner_radius = egui::CornerRadius::same(10);
    st.visuals.selection.bg_fill = pal.accent.gamma_multiply(0.45);
    st.visuals.extreme_bg_color = pal.text.gamma_multiply(0.07);   // text-field fill: a little lighter than the window
    w.inactive.bg_stroke = Stroke::new(1.0, pal.border.gamma_multiply(0.55));
    w.noninteractive.bg_stroke = Stroke::new(1.0, pal.border.gamma_multiply(0.45));
    st.visuals.selection.stroke = Stroke::new(1.0, pal.accent);
    st.spacing.text_edit_width = 220.0;
    st.spacing.button_padding = egui::vec2(14.0, 6.0);
    st.spacing.item_spacing = egui::vec2(8.0, 6.0);
    st.spacing.interact_size.y = 28.0;
}

/// A prominent action button (filled with `color`), for the confirming choice in a dialog.
fn primary_button(text: &str, color: Color32) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text).color(Color32::WHITE).strong()).fill(color).stroke(Stroke::NONE)
}

/// iOS-style switch with a trailing label. Returns the response (use `.changed()`).
fn switch(ui: &mut egui::Ui, on: &mut bool, label: &str) -> egui::Response {
    let accent = ui.visuals().selection.stroke.color;
    let text_col = ui.visuals().text_color();
    let font = egui::TextStyle::Body.resolve(ui.style());
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, text_col);
    let (w, h): (f32, f32) = (34.0, 20.0);
    let size = egui::vec2(w + 10.0 + galley.size().x, h.max(galley.size().y));
    let (rect, mut resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if resp.clicked() { *on = !*on; resp.mark_changed(); }
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let track = egui::Rect::from_min_size(egui::pos2(rect.left(), rect.center().y - h / 2.0), egui::vec2(w, h));
    let off_col = text_col.gamma_multiply(0.22);
    let col = egui::Color32::from_rgba_unmultiplied(
        (off_col.r() as f32 + (accent.r() as f32 - off_col.r() as f32) * t) as u8,
        (off_col.g() as f32 + (accent.g() as f32 - off_col.g() as f32) * t) as u8,
        (off_col.b() as f32 + (accent.b() as f32 - off_col.b() as f32) * t) as u8,
        255,
    );
    let p = ui.painter();
    p.rect_filled(track, h / 2.0, col);
    if resp.hovered() { p.rect_stroke(track, h / 2.0, Stroke::new(1.0, accent.gamma_multiply(0.7)), egui::StrokeKind::Outside); }
    let knob_x = track.left() + h / 2.0 + t * (w - h);
    p.circle_filled(egui::pos2(knob_x, track.center().y), h / 2.0 - 3.0, egui::Color32::WHITE);
    p.galley(egui::pos2(rect.left() + w + 10.0, rect.center().y - galley.size().y / 2.0), galley, text_col);
    resp
}

/// Section heading for Settings: small, dim, upper-case, with room above.
fn section_heading(ui: &mut egui::Ui, pal: &Palette, text: &str) {
    ui.add_space(14.0);
    ui.label(RichText::new(text.to_uppercase()).size(11.0).strong().color(pal.accent));
    ui.add_space(4.0);
}

/// Context-menu look: flat left-aligned rows that highlight on hover (no button chrome).
fn flat_menu_style(st: &mut egui::Style, pal: &Palette) {
    egui::containers::menu::menu_style(st);
    st.spacing.button_padding = egui::vec2(12.0, 6.0);
    st.spacing.item_spacing = egui::vec2(0.0, 2.0);
    st.spacing.menu_margin = Margin::same(6);
    let r = egui::CornerRadius::same(7);
    for w in [&mut st.visuals.widgets.inactive, &mut st.visuals.widgets.hovered, &mut st.visuals.widgets.active, &mut st.visuals.widgets.open] {
        w.corner_radius = r;
    }
    st.visuals.widgets.hovered.weak_bg_fill = pal.accent.gamma_multiply(0.22);
    st.visuals.widgets.active.weak_bg_fill = pal.accent.gamma_multiply(0.35);
    st.visuals.widgets.open.weak_bg_fill = pal.accent.gamma_multiply(0.18);
}

/// One full-width, left-aligned menu row.
fn menu_item(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>) -> egui::Response {
    ui.add(egui::Button::new(text).min_size(egui::vec2(ui.available_width(), 0.0)))
}

fn take_count(ui: &mut egui::Ui, mods: egui::Modifiers, key: Key) -> usize {
    let mut c = 0;
    while c < 500 && ui.input_mut(|i| i.consume_key(mods, key)) {
        c += 1;
    }
    c
}

/// True when the query text field has a non-empty selection (then Ctrl+C/X belong to the text).
fn query_has_selection(ctx: &egui::Context) -> bool {
    egui::TextEdit::load_state(ctx, egui::Id::new("query"))
        .and_then(|st| st.cursor.char_range())
        .map(|r| r.primary.index != r.secondary.index)
        .unwrap_or(false)
}

/// Local path for a result: local rows are already paths; remote rows map through the gdrive mount.
fn local_path(remote: &str) -> PathBuf {
    if remote.starts_with('/') {
        PathBuf::from(remote)
    } else {
        PathBuf::from(format!("{}/{}", cfg().mount_root, short_name(remote)))
    }
}

/// Handlers for a mime type, from `gio mime`: (desktop id, display name).
fn handlers_for(mime: &str) -> Vec<(String, String)> {
    let out = std::process::Command::new("gio").arg("mime").arg(mime).output();
    let Ok(out) = out else { return Vec::new() };
    let mut v = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut t = line.trim();
        // the first line reads `Default application for "<mime>": <id>.desktop`; keep only the id
        if t.starts_with("Default application for") {
            t = t.rsplit(": ").next().unwrap_or(t).trim();
        }
        if let Some(id) = t.strip_suffix(".desktop") {
            let id = format!("{id}.desktop");
            let name = desktop_name(&id).unwrap_or_else(|| id.clone());
            if !v.iter().any(|(i, _): &(String, String)| i == &id) {
                v.push((id, name));
            }
        }
    }
    v
}

fn desktop_name(id: &str) -> Option<String> {
    for dir in ["/usr/share/applications", &format!("{}/.local/share/applications", std::env::var("HOME").unwrap_or_default())] {
        if let Ok(t) = std::fs::read_to_string(format!("{dir}/{id}")) {
            for line in t.lines() {
                if let Some(n) = line.strip_prefix("Name=") {
                    return Some(n.to_string());
                }
            }
        }
    }
    None
}

/// extension -> mime from the shared-mime-info database (loaded once)
fn mime_globs() -> &'static HashMap<String, String> {
    static G: std::sync::OnceLock<HashMap<String, String>> = std::sync::OnceLock::new();
    G.get_or_init(|| {
        let mut best: HashMap<String, (u32, String)> = HashMap::new();
        for f in ["/usr/share/mime/globs2"] {
            let Ok(t) = std::fs::read_to_string(f) else { continue };
            for l in t.lines() {
                let mut it = l.splitn(4, ':');
                let (Some(w), Some(m), Some(g)) = (it.next(), it.next(), it.next()) else { continue };
                let Some(ext) = g.strip_prefix("*.") else { continue };
                if ext.contains(['*', '?', '[']) { continue; }
                let w: u32 = w.parse().unwrap_or(50);
                let e = ext.to_ascii_lowercase();
                if best.get(&e).map_or(true, |(bw, _)| w > *bw) { best.insert(e, (w, m.to_string())); }
            }
        }
        best.into_iter().map(|(k, (_, m))| (k, m)).collect()
    })
}

/// Mime type of a result. Decided from the file NAME (instant, no I/O): sniffing the content with `file`
/// would read the file, and on the Drive mount that means downloading it while the UI thread waits.
/// Only names without a known extension on a non-mount path fall back to content sniffing.
fn mime_of(path: &Path) -> String {
    let name = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let g = mime_globs();
    let mut rest = name.as_str();
    while let Some(dot) = rest.find('.') {
        rest = &rest[dot + 1..];
        if let Some(m) = g.get(rest) { return m.clone(); }
    }
    if path.starts_with(PathBuf::from(&cfg().mount_root)) { return "application/octet-stream".into(); }
    std::process::Command::new("file").arg("--mime-type").arg("-b").arg(path).output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| "application/octet-stream".into())
}

/// file:// URI for a local path (percent-encoding the characters that matter).
fn file_uri(p: &Path) -> String {
    let mut out = String::from("file://");
    for b in p.to_string_lossy().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Put file URIs on the Wayland clipboard so a file manager can paste them.
fn clipboard_files(paths: &[PathBuf], cut: bool) {
    let uris: Vec<String> = paths.iter().map(|p| file_uri(p)).collect();
    let gnome = format!("{}\n{}", if cut { "cut" } else { "copy" }, uris.join("\n"));
    for (mime, body) in [
        ("x-special/gnome-copied-files", gnome),
        ("text/uri-list", uris.join("\r\n") + "\r\n"),
    ] {
        if let Ok(mut child) = std::process::Command::new("wl-copy").arg("--type").arg(mime)
            .stdin(std::process::Stdio::piped()).spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                use std::io::Write;
                let _ = stdin.write_all(body.as_bytes());
            }
            let _ = child.wait();
        }
    }
}

/// Column x-positions for a row/header spanning [left, right]: name | path | size | modified | score.
/// Column x-positions for a row/header spanning [left, right]: name | path | size | modified | score.
/// `f` holds each column's share of the width (sums to 1), so the columns scale with the window.
struct Cols { name_x: f32, path_x: f32, path_r: f32, size_r: f32, pages_x: f32, date_x: f32, score_r: f32, extra_x: f32, right: f32 }
const MIN_FRAC: f32 = 0.04;
const DEFAULT_COLS: [f32; 5] = [0.30, 0.40, 0.10, 0.14, 0.06];
/// `nx` extra attribute columns (/at) of EXTRA_W each sit at the end of the row.
fn cols(left: f32, right: f32, f: &[f32; 5], show_score: bool, nx: usize) -> Cols {
    let w = (right - left).max(1.0);
    // size, modified and score hold fixed-width text, so they are exactly as wide as it needs (no gap before the preview pane,
    // no overflow into it in a narrow window); name and path share everything else in the ratio of their fractions
    let mins = [0.0, 0.0, SIZE_MIN_W, DATE_MIN_W, if show_score { SCORE_MIN_W } else { 0.0 }];
    let mut wd: Vec<f32> = f.iter().map(|x| x * w).collect();
    if !show_score { wd[4] = 0.0; }        // no score column: its share goes to name and path, the list ends at MODIFIED
    for i in 2..5 { wd[i] = mins[i]; }
    wd[2] += PAGES_W;                        // the #P column sits at the end of the size column's share       // fixed-width text: exactly as wide as it needs, the rest of the width is for name and path
    let fixed: f32 = wd[2] + wd[3] + wd[4] + EXTRA_W * nx as f32;
    let flex = (w - fixed).max(NAME_MIN_W + PATH_MIN_W);
    let share = (wd[0] + wd[1]).max(1.0);
    wd[0] = (flex * wd[0] / share).clamp(NAME_MIN_W, flex - PATH_MIN_W);
    wd[1] = flex - wd[0];
    let x1 = left + wd[0];
    let x2 = x1 + wd[1];
    let x3 = x2 + wd[2];
    let x4 = x3 + wd[3];
    Cols { name_x: left, path_x: x1, path_r: x2, size_r: x2, pages_x: x2 + SIZE_MIN_W, date_x: x3, score_r: x4, extra_x: x4 + if show_score { SCORE_MIN_W } else { 0.0 }, right }
}
const SIZE_MIN_W: f32 = 76.0;
const PAGES_W: f32 = 44.0;
const DATE_MIN_W: f32 = 116.0;
const SCORE_MIN_W: f32 = 44.0;
const EXTRA_W: f32 = 140.0;
const NAME_MIN_W: f32 = 60.0;
const PATH_MIN_W: f32 = 60.0;

/// Totals over every match, computed by the server.
#[derive(Deserialize, Clone, Default)]
struct Stats {
    size: u64,
    #[serde(default)]
    dmin: Option<String>,
    #[serde(default)]
    dmax: Option<String>,
    #[serde(default)]
    kinds: Vec<(String, usize)>,
    /// the totals come from a sample (huge result sets), so they are shown with a leading ≈
    #[serde(default)]
    approx: bool,
}

#[derive(Deserialize)]
struct Reply {
    #[serde(default)]
    stats: Option<Stats>,
    count: usize,
    results: Vec<Hit>,
    /// the columns the server resolved from /at /rt /ft (built-in ones first, then document attributes)
    #[serde(default)]
    columns: Vec<String>,
    #[serde(default)]
    errors: Vec<String>,
    /// /group by parent folder: the folders' own dates modified (filled in by fetch_meta, not by the server's /query)
    #[serde(skip)]
    dirs: HashMap<String, String>,
}

/// Colours from the live Material You scheme (same file the quickshell pickers read).
#[derive(Clone, Copy)]
struct Palette {
    bg: Color32,
    text: Color32,
    dim: Color32,
    border: Color32,
    accent: Color32,
    error: Color32,
}

fn hex(s: &str) -> Option<Color32> {
    let s = s.strip_prefix('#')?;
    if s.len() != 6 { return None; }
    let v = u32::from_str_radix(s, 16).ok()?;
    Some(Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

fn load_palette(scheme: &str) -> Palette {
    let fallback = Palette {
        bg: Color32::from_rgb(0x1a, 0x1a, 0x1a),
        text: Color32::from_rgb(0xd8, 0xde, 0xe9),
        dim: Color32::from_rgb(0xa0, 0xa8, 0xb0),
        border: Color32::from_rgb(0x59, 0x59, 0x59),
        accent: Color32::from_rgb(0x33, 0xcc, 0xff),
        error: Color32::from_rgb(0xff, 0x55, 0x55),
    };
    let Ok(text) = std::fs::read_to_string(scheme) else { return fallback };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return fallback };
    let g = |k: &str, d: Color32| v.get(k).and_then(|x| x.as_str()).and_then(hex).unwrap_or(d);
    Palette {
        bg: g("surface", fallback.bg),
        text: g("onSurface", fallback.text),
        dim: g("onSurfaceVariant", fallback.dim),
        border: g("outlineVariant", fallback.border),
        accent: g("primary", fallback.accent),
        error: g("error", fallback.error),
    }
}

/// One page of results for a query, sorted on the server.
fn fetch_page(q: &str, sort: &str, desc: bool, page: usize, seq: u64) -> Result<Reply, String> {
    let url = format!("{}/query", cfg().server);
    ureq::get(&url)
        .query("q", q)
        .query("sort", sort)
        .query("desc", if desc { "1" } else { "0" })
        .query("offset", &(page * PAGE).to_string())
        .query("top", &PAGE.to_string())
        .query("seq", &seq.to_string())
        .query("cid", &std::process::id().to_string())
        .timeout(Duration::from_secs(120))
        .call()
        .map_err(|e| format!("search server unreachable: {e}"))
        .and_then(|resp| resp.into_string().map_err(|e| e.to_string()))
        .and_then(|body| serde_json::from_str::<Reply>(&body).map_err(|e| e.to_string()))
}

/// rows the /group metadata window holds; a bigger result set is grouped on its first GROUP_CAP rows
const GROUP_CAP: usize = 20000;
/// the page number a metadata reply is tagged with
const META_PAGE: usize = usize::MAX;

/// The first GROUP_CAP rows of a query, names and sizes and dates only (no thumbnails queued).
fn fetch_meta(q: &str, sort: &str, desc: bool, seq: u64, pf: &[group::Spec]) -> Result<Reply, String> {
    let url = format!("{}/query", cfg().server);
    ureq::get(&url)
        .query("q", q)
        .query("sort", sort)
        .query("desc", if desc { "1" } else { "0" })
        .query("offset", "0")
        .query("top", &GROUP_CAP.to_string())
        .query("nothumb", "1")
        .query("seq", &seq.to_string())
        .query("cid", &std::process::id().to_string())
        .timeout(Duration::from_secs(120))
        .call()
        .map_err(|e| format!("search server unreachable: {e}"))
        .and_then(|resp| resp.into_string().map_err(|e| e.to_string()))
        .and_then(|body| serde_json::from_str::<Reply>(&body).map_err(|e| e.to_string()))
        .map(|mut r| {
            // folders are catalog entries with a date modified of their own: ask for those of the groups' folders
            let mut labels: std::collections::BTreeSet<String> = Default::default();
            for spec in pf { for h in &r.results { labels.insert(group::group_value(spec, &h.remote, "").1); } }
            labels.retain(|l| l.starts_with('/'));
            if !labels.is_empty() {
                let body = serde_json::json!({ "paths": labels });
                if let Ok(resp) = ureq::post(&format!("{}/mtimes", cfg().server)).timeout(Duration::from_secs(60)).set("Content-Type", "application/json").send_string(&body.to_string()) {
                    if let Some(m) = resp.into_string().ok().and_then(|t| serde_json::from_str::<HashMap<String, Option<String>>>(&t).ok()) {
                        r.dirs = m.into_iter().filter_map(|(k, v)| v.map(|v| (k, v))).collect();
                    }
                }
            }
            r
        })
}

/// background query results come back tagged with the request sequence number
/// One Recoll snippet of a file: page (when the format has pages), text, and match byte ranges.
#[derive(Deserialize, Clone)]
struct Snip {
    page: Option<i64>,
    text: String,
    ranges: Vec<(usize, usize)>,
}
#[derive(Deserialize)]
struct SnipReply {
    #[serde(default)]
    snippets: Vec<Snip>,
    #[serde(default)]
    error: Option<String>,
}
enum SnipState { Loading, Done(Vec<Snip>), Failed(String) }

fn fetch_snippets(remote: &str, q: &str) -> Result<Vec<Snip>, String> {
    let url = format!("{}/snippets", cfg().server);
    let r = ureq::get(&url).query("remote", remote).query("q", q)
        .timeout(Duration::from_secs(60)).call()
        .map_err(|e| format!("search server unreachable: {e}"))
        .and_then(|resp| resp.into_string().map_err(|e| e.to_string()))
        .and_then(|body| serde_json::from_str::<SnipReply>(&body).map_err(|e| e.to_string()))?;
    match r.error { Some(e) => Err(e), None => Ok(r.snippets) }
}

/// True for a `/fts` (full-text search) query: those results get a snippet preview pane.
fn is_fts(q: &str) -> bool {
    // a content search (/fts or /chroma, with an optional /<index>) anywhere in the query: whatever is written before it is
    // the name filter it runs on top of. A //tag owns the token after it, so `//path /fts` is no verb.
    let toks = tokenize(q);
    let mut i = 0;
    while i < toks.len() {
        let t = toks[i].as_str();
        if t.starts_with("//") || t.starts_with("!//") { i += 2; continue; }
        if let Some(rest) = t.strip_prefix('/') {
            if matches!(rest.split('/').next().unwrap_or(""), "fts" | "full-text-search" | "chroma" | "semantic") { return true; }
        }
        i += 1;
    }
    false
}

enum Boot { People(Vec<String>), Facets(FacetsReply) }

struct Fetch {
    seq: u64,
    page: usize,
    query: String,
    result: Result<Reply, String>,
}

struct App {
    pal: Palette,
    query: String,
    last_sent: String,
    last_change: Instant,
    /// live refresh: the server's data version (polled once a second), the one the shown results are from, last user input
    ver: Arc<AtomicU64>,
    ver_applied: u64,
    last_input: Instant,
    /// an in-place refresh is under way (rows stay on screen; pages are replaced as they arrive)
    refreshing: bool,
    last_refresh: Instant,
    settings: Settings,
    settings_open: bool,
    /// the text of the last selection made in a preview snippet (for the right-click Copy), and whether a snippet has the keyboard focus
    snip_sel: String,
    snip_focus: bool,
    /// the selection (snippet number, range) to put back after a right-click, and the snippet whose menu is being kept open
    snip_range: Option<(usize, egui::text::CCursorRange)>,
    snip_keep: Option<usize>,
    snip_key: Option<(String, String)>,
    /// Settings > Indexing: the lists being edited, the text boxes, the last run's state/message, when it was last asked
    idx: IndexDirs,
    idx_loaded: bool,
    /// the server's description of the real setup (config excludes, content indexes, schedule), fetched when Settings opens
    idx_info: serde_json::Value,
    idx_exclude_input: String,
    idx_path_input: String,
    idx_fts_input: String,
    idx_state: String,
    idx_msg: String,
    idx_polled: Instant,
    appmenu: Arc<AppMenu>,
    keys: Keymap,
    /// shortcut being rebound in the settings window: (action, index of the chord, or the number of chords to add one)
    rebind: Option<(&'static str, usize)>,
    rebind_msg: String,
    /// the Material You scheme file (rewritten when the wallpaper changes): when it changes the colours are reloaded live
    scheme_mtime: Option<std::time::SystemTime>,
    scheme_check: Instant,
    cursor_end: bool,
    seq: u64,
    snip_tx: Sender<(String, String, Result<Vec<Snip>, String>)>,
    snip_rx: Receiver<(String, String, Result<Vec<Snip>, String>)>,
    /// people and facets arrive from background threads: they used to block the first frame (up to a second or two on a
    /// cold server, where /people also holds the lock the first query needs)
    boot_rx: Receiver<Boot>,
    boot_tx: Sender<Boot>,
    people_asked: bool,
    /// preview pane: snippets per (file, query)
    snips: HashMap<(String, String), SnipState>,
    tx: Sender<Fetch>,
    /// lets worker threads wake the UI the moment a reply arrives
    wake: egui::Context,
    /// sharp PDF first pages: remotes wanted (sent from the grid), and finished (remote, thumb path)
    hq_map: HashMap<String, String>,
    hq_asked: HashMap<String, Instant>,
    /// columns in the thumbnail grid as laid out last frame (arrow keys move by this many)
    grid_cols: usize,
    /// /group: the parsed command of the current query, and (once the metadata window arrived) the layout
    /// built from it. `total` is then the number of VISIBLE rows (collapsed groups left out), every row index
    /// the list code uses is a position in that sequence, and `grows` maps it back to the server's index.
    group: Option<group::Parsed>,
    gmeta: Vec<Hit>,
    gmeta_seq: u64,
    gfull: Vec<group::Entry>,
    gvis: Vec<group::Entry>,
    grows: Vec<usize>,
    gslot_v: Vec<Option<usize>>,
    gslot_of_v: Vec<usize>,
    gcollapsed: std::collections::HashSet<String>,
    /// /g/.../collapse has already folded the sections of this query's layout
    gseeded: bool,
    /// a new query's metadata has not arrived yet: its layout starts with fresh fold state
    gfresh: bool,
    gnote: String,
    /// per group id: (bytes, pages) summed over every row under the header, nested groups included
    gagg: HashMap<String, (u64, u64)>,
    /// folder path -> its own date modified (the server's, else the newest file inside)
    gdirs: HashMap<String, String>,
    server_total: usize,
    /// a group header clicked this frame (folded after the frame's drawing)
    pending_fold: Option<String>,
    shot_frames: u32,
    hq_tx: Sender<String>,
    hq_rx: Receiver<(String, String)>,
    rx: Receiver<Fetch>,
    /// total matches for the current query and the pages fetched so far (page index -> rows)
    total: usize,
    pages: HashMap<usize, Vec<Hit>>,
    pending: HashSet<usize>,
    req_q: String,
    req_sort: String,
    req_desc: bool,
    selected: usize,
    /// multi-selection: rows between `anchor` and `selected` (inclusive) are selected
    anchor: Option<usize>,
    /// delete confirmation: the exact local files that would be trashed, and the typed confirmation
    trash_pending: Option<Vec<(PathBuf, u64)>>,
    trash_typed: String,
    trash_perm: bool,
    /// search tabs: each holds its query (the current tab's entry is only refreshed when leaving it)
    tabs: Vec<String>,
    tab_cur: usize,
    /// per tab: its finished results, kept when leaving it so coming back needs no new search (plain queries only)
    tab_snaps: Vec<Option<TabSnap>>,
    /// context menu: where it is shown and which hit it was opened for
    menu_at: Option<egui::Pos2>,
    menu_hit: Option<usize>,
    /// last drawn rectangle per hit (list view), used to place the menu for F10
    row_rects: HashMap<usize, egui::Rect>,
    menu_fresh: bool,
    /// search history (oldest first), persisted to the data dir, one query per line
    history: Vec<String>,
    /// modification times of the shared history / settings files as last read (other windows write them too)
    hist_mtime: Option<std::time::SystemTime>,
    set_mtime: Option<std::time::SystemTime>,
    /// Ctrl+R / F4 popup: open flag, highlighted row, and the query text last recorded
    hist_popup: bool,
    /// Up/Down in the query box: position in the history (0 = newest) while browsing, the text typed before, and the text last put in the box
    hist_pos: Option<usize>,
    hist_draft: String,
    hist_applied: String,
    hist_sel: usize,
    /// false until the user arrows/Ctrl+J down into the popup: nothing is highlighted before that
    hist_picked: bool,
    last_recorded: String,
    /// mime type of the hit the menu / properties were opened for (computed once, on open)
    menu_mime: Option<String>,
    /// local files the open-with menu acts on: the whole multi-selection when the right-clicked row is in it, else that row
    menu_paths: Vec<PathBuf>,
    /// the menu's files are of more than one mime type (then only Group Open is offered)
    menu_mixed: bool,
    props_mime: String,
    /// true while keyboard focus is in the result list (query box is not auto-focused then)
    list_focus: bool,
    /// properties dialog for one hit
    props: Option<usize>,
    /// cached "Open with" handlers per mime type
    handlers: HashMap<String, Vec<(String, String)>>,
    status: String,
    busy: bool,
    busy_since: Instant,
    /// the list's current scroll offset (from the last frame), for scrolling only when the selection leaves the view
    list_off: f32,
    textures: HashMap<String, TextureHandle>,
    missing: HashSet<String>,
    first_frame: bool,
    close_now: bool,
    people: Vec<String>,
    /// year-months present in the index (for //dm completion) and file kinds (for //mime)
    facets: FacetsReply,
    /// column widths as fractions of the row (drag the header boundaries to change)
    col_frac: [f32; 5],
    /// document-attribute columns added with /at (the server resolves /at /rt /ft; built-in columns are always shown here)
    extra_cols: Vec<String>,
    /// thumbnail size in px; Ctrl+wheel / pinch changes it; at GRID_ZOOM and above the results show as a grid
    thumb: f32,
    /// height of the results viewport last frame; sets how far PgUp/PgDn move
    results_h: f32,
    /// set by keyboard movement; the views scroll the cursor into sight once, then clear it
    scroll_pending: bool,
    /// totals for the status bar (size, dates, file types) from the page-0 reply
    stats: Option<Stats>,
    /// Ctrl+J/K/H/L chord currently held (its auto-repeats may lose the Ctrl modifier)
    chord_key: Option<Key>,
    /// grid scroll offset after the last frame (for keeping the grid still while the selection moves)
    grid_off: f32,
    /// first result in view as of the last frame, and the layout (view, columns, cell size) it was measured in:
    /// when zoom or the window width changes the layout, the view scrolls back to this result instead of keeping the pixel offset
    anchor_v: usize,
    /// where the view's centre falls within the anchor item (0 = its top edge, 1 = its bottom edge)
    anchor_dy: f32,
    /// a /group section header the cursor is on (its id); the rows are not highlighted while one is
    sel_header: Option<String>,
    view_sig: (u8, usize, u32),
    popup: bool,
    /// /face pane: indexed faces as crops to pick from (no names involved)
    face_pane: Option<FacePane>,
    /// //path pane: folders matching the fragment being typed, listed virtually
    path_pane: Option<PathPane>,
    cands: Vec<(String, String)>, // (replacement text, label)
    cand_sel: usize,
    /// Ctrl+Space AND-narrowing: where the first phrase of the completion began
    cand_multi: Option<usize>,
    /// query text as of the last frame, so the popup only re-narrows when it really changed
    popup_q: String,
}

#[derive(Deserialize)]
struct PeopleReply {
    people: Vec<String>,
    /// year-months present in the index (for //dm completion) and file kinds (for //mime)
    facets: FacetsReply,
}

/// Completion candidates for the fragment at the end of `q`.
/// Returns (byte index where the fragment starts, candidates).
/// `completions` with Ctrl+Space AND-narrowing: from `multi` (where the first phrase began) on, every
/// space-separated word must appear in a candidate, e.g. `/g/d` Ctrl+Space `th` keeps `/g/depth` only.
fn completions_multi(q: &str, facets: &FacetsReply, history: &[String], multi: Option<usize>) -> (usize, Vec<(String, String)>) {
    let Some(ms) = multi.filter(|&m| m <= q.len() && q.is_char_boundary(m)) else { return completions(q, facets, history) };
    let mut words = q[ms..].split_whitespace();
    let first = words.next().unwrap_or("");
    let rest: Vec<String> = words.map(|w| w.to_lowercase()).collect();
    let (start, cands) = completions(&format!("{}{}", &q[..ms], first), facets, history);
    (start, cands.into_iter().filter(|(rep, _)| { let r = rep.to_lowercase(); rest.iter().all(|w| r.contains(w.as_str())) }).collect())
}

/// The columns shown after the column verbs among `words` (the query before the one being completed), left to right
/// from the defaults: /at appends matches, /rt removes them, /ft keeps only them (substring match per comma key).
fn shown_columns(words: &[&str], vocab: &[String]) -> Vec<String> {
    let mut cur: Vec<String> = ["name", "path", "size", "pages", "date"].iter().map(|s| s.to_string()).collect();
    let mut i = 0;
    while i < words.len() {
        let t = words[i].to_lowercase();
        let op = match t.as_str() { "/at" | "/add-type" => 1, "/rt" | "/remove-type" => 2, "/ft" | "/filter-type" => 3, _ => 0 };
        if op > 0 {
            if let Some(k) = words.get(i + 1).filter(|k| !k.starts_with(['/', '"', '!'])) {
                let keys: Vec<String> = k.to_lowercase().split(',').filter(|x| !x.is_empty()).map(String::from).collect();
                let hit = |n: &str| keys.iter().any(|k| n.to_lowercase().contains(k.as_str()));
                match op {
                    1 => { for n in vocab { if hit(n) && !cur.contains(n) { cur.push(n.clone()); } } }
                    2 => cur.retain(|n| !hit(n)),
                    _ => cur.retain(|n| hit(n)),
                }
                i += 2;
                continue;
            }
        }
        i += 1;
    }
    cur
}

fn completions(q: &str, facets: &FacetsReply, history: &[String]) -> (usize, Vec<(String, String)>) {
    let start = q.rfind(char::is_whitespace).map(|i| i + q[i..].chars().next().unwrap().len_utf8()).unwrap_or(0);
    // a leading "!" negates the term being typed (query-dsl.md "Negation"): complete what follows it
    let start = if q[start..].starts_with('!') { start + 1 } else { start };
    let frag = &q[start..];
    let prev = q[..start].split_whitespace().last().unwrap_or("");
    let prev = prev.strip_prefix('!').unwrap_or(prev);
    let mut out = Vec::new();
    // values for a tag that takes one: (value, label)
    let values_for = |tag: &str| -> Vec<(String, String)> {
        match tag {
            "dm" => facets.dates.iter().map(|d| (d.clone(), "modified in this month".to_string())).collect(),
            "ext" | "extension" => facets.exts.iter().map(|e| (format!(".{e}"), "file extension".to_string())).collect(),
            "mime" => facets.mimes.iter().map(|m| (m.clone(), "file kind".to_string())).collect(),
            "size" => vec![
                ("<100K".into(), "smaller than 100 KiB".into()),
                (">100K".into(), "larger than 100 KiB".into()),
                ("<1M".into(), "smaller than 1 MiB".into()),
                (">1M".into(), "larger than 1 MiB".into()),
                ("<10M".into(), "smaller than 10 MiB".into()),
                (">10M".into(), "larger than 10 MiB".into()),
                ("<100M".into(), "smaller than 100 MiB".into()),
                (">100M".into(), "larger than 100 MiB".into()),
                ("<1G".into(), "smaller than 1 GiB".into()),
                (">1G".into(), "larger than 1 GiB".into()),
                ("<10G".into(), "smaller than 10 GiB".into()),
                (">10G".into(), "larger than 10 GiB".into()),
            ],
            _ => Vec::new(),
        }
    };
    const TAGS: [(&str, &str); 7] = [
        ("name", "file name contains"),
        ("path", "folder path contains"),
        ("size", "file size, e.g. >5M or <200K"),
        ("dm", "date modified, pick a month"),
        ("mime", "file kind: image, pdf, text, code, ..."),
        ("ext", "file extension, e.g. .pdf or .csv"),
        ("file", "file-name search mode"),
    ];
    if matches!(prev.to_lowercase().as_str(), "/at" | "/add-type" | "/rt" | "/remove-type" | "/ft" | "/filter-type") && !frag.starts_with('/') && !frag.starts_with('"') {
        // keys of /at /rt /ft: a comma list of column names, each matched as a substring
        let c = frag.rfind(',').map(|i| i + 1).unwrap_or(0);
        let f = frag[c..].to_lowercase();
        let have: Vec<String> = frag[..c].split(',').map(|x| x.to_lowercase()).collect();
        let builtin = ["name", "path", "size", "pages", "date"].map(String::from);
        let vocab: Vec<String> = if facets.columns.is_empty() { builtin.to_vec() } else { facets.columns.clone() };
        // /at offers only the types not shown yet (defaults plus earlier column verbs of this query)
        let shown: Vec<String> = if matches!(prev.to_lowercase().as_str(), "/at" | "/add-type") {
            let before: Vec<&str> = q[..start].split_whitespace().collect();
            shown_columns(&before[..before.len().saturating_sub(1)], &vocab)
        } else { Vec::new() };
        for n in vocab {
            if n.to_lowercase().contains(&f) && !have.contains(&n.to_lowercase()) && !shown.contains(&n) { out.push((format!("{}{} ", &frag[..c], n), facets.column_info.get(&n).cloned().unwrap_or_else(|| "column".to_string()))); }
        }
        return (start, out);
    }
    if frag.starts_with('/') && !frag.starts_with("//") && !frag.contains(' ') && !prev.starts_with("//") {
        // a lone "/" lists every verb
        const VERBS: [(&str, &str); 25] = [
            ("/at ", "(/add-type) show more columns: /at owner,project  (owner, project, status ... any document attribute)"),
            ("/rt ", "(/remove-type) hide columns: /rt pages,size"),
            ("/ft ", "(/filter-type) show only these columns: /ft name,path,owner"),
            ("/add-type ", "(/at) show more columns"),
            ("/remove-type ", "(/rt) hide columns"),
            ("/filter-type ", "(/ft) show only these columns"),
            ("/fts ", "full-text search over every content index: /fts beta design //mime pdf"),
            ("/chroma ", "files whose text is closest in meaning (semantic): /chroma clash tolerances for BIM"),
            ("/clip ", "photos matching what they show (CLIP text): /clip brick"),
            ("/face ", "photos showing a registered person: /face daniel"),
            ("/s ", "(/sort) order the results by a field, e.g. /s size desc"),
            ("/sort ", "(/s) order the results by a field, e.g. /sort size desc"),
            ("/g ", "(/group) fold the results into sections, e.g. /g dm/week or /g pf/2"),
            ("/group ", "(/g) fold the results into sections, e.g. /group dm/week"),
            ("/dotfiles ", "only paths with a dot component (!/dotfiles leaves them out; hidden by default via Default exclude)"),
            ("/show-backup ", "include restic backups and btrfs snapshots (this search only)"),
            ("/hide-backup ", "leave out restic backups and btrfs snapshots"),
            ("/show-backup-restic ", "include restic backups only"),
            ("/hide-backup-restic ", "leave out restic backups"),
            ("/show-backup-btrfs ", "include btrfs snapshots only"),
            ("/hide-backup-btrfs ", "leave out btrfs snapshots"),
            ("/show-fts-rvt ", "content searches (/fts, /chroma) include Revit files: rvt rfa rte rft"),
            ("/hide-fts-rvt ", "content searches leave out Revit files"),
            ("/show-fts-dwg ", "content searches include AutoCAD drawings"),
            ("/hide-fts-dwg ", "content searches leave out AutoCAD drawings"),
        ];
        for (v, label) in VERBS {
            if v.starts_with(frag) && !frag[1..].contains('/') { out.push((v.to_string(), label.to_string())); }
        }
        // the shorthands' own arguments, listed up front like the launcher does
        // (once the fragment holds a second slash the /s/ and /g/ branches below own the list)
        if !frag[1..].contains('/') {
        for (name, _) in SORT_FIELDS.iter() {
            let v = format!("/s {name}");
            if v.starts_with(frag) { out.push((v, "(/sort) sort field".to_string())); }
        }
        for name in GROUP_TYPES.iter().copied().chain(["pf"]) {
            let v = format!("/g {name}");
            if v.starts_with(frag) { out.push((v, "(/group) group by".to_string())); }
        }
        }
    }
    // new form (2026-11-21): `/s <keys> [dir]` and `/g <keys>[/part...]` take their keys as the next token. The word(s)
    // before the fragment decide the stage: keys after a bare `/s`, a direction after `/s <keys>`, group keys after a bare `/g`.
    let words: Vec<&str> = q[..start].split_whitespace().collect();
    let w1 = words.last().copied().unwrap_or("");
    let w2 = if words.len() >= 2 { words[words.len() - 2] } else { "" };
    let spaced_g = !frag.starts_with('/') && (w1 == "/g" || w1 == "/group");
    if !frag.starts_with('/') && (w1 == "/s" || w1 == "/sort") {
        let comma = frag.rfind(',').map(|c| c + 1).unwrap_or(0);
        let f = frag[comma..].to_lowercase();
        for (name, _) in SORT_FIELDS.iter() {
            if name.contains(f.as_str()) { out.push((format!("{}{name}", &frag[..comma]), "sort field".to_string())); }
        }
        return (start, out);
    }
    if !frag.starts_with('/') && (w2 == "/s" || w2 == "/sort") && !w1.starts_with(|c| c == '/' || c == '!' || c == '"') {
        let d = frag.to_lowercase();
        for (word, full) in [("asc", "ascending"), ("desc", "descending")] {
            if full.starts_with(d.as_str()) { out.push((format!("{word} "), "sort direction".to_string())); }
        }
        return (start, out);
    }
    if let Some(chain) = frag.strip_prefix("/group/").or_else(|| frag.strip_prefix("/g/")).or_else(|| if spaced_g { Some(frag) } else { None }) {
        // `/g/<keys>[/<bucket|level|dir>...]`: a type after the last comma, or the next trailing part
        let head = &frag[..frag.len() - chain.len()];
        if let Some((keys, tail)) = chain.split_once('/') {
            let tparts: Vec<String> = tail.split('/').map(|t| t.to_lowercase()).collect();
            let last = tparts.last().cloned().unwrap_or_default();
            let before = &tparts[..tparts.len() - 1];
            let base = &frag[..frag.len() - last.len()];
            let _ = keys;
            let is_s = |t: &String| t == "s" || t == "sort";
            if before.last().map_or(false, is_s) {
                // `.../s/<field>`: what the sections are ordered by (count = rows in the section)
                for name in SORT_FIELDS.iter().map(|(n, _)| *n).chain(["count"]) {
                    if name.contains(last.as_str()) { out.push((format!("{base}{name}"), "order sections by".to_string())); }
                }
            } else if before.len() >= 2 && is_s(&before[before.len() - 2]) {
                // `.../s/<field>/<dir>`
                for (word, full) in [("asc", "smallest / oldest first"), ("desc", "biggest / newest first (default)")] {
                    if word.starts_with(last.as_str()) { out.push((format!("{base}{word} "), full.to_string())); }
                }
            } else {
                let sorted_already = before.iter().any(is_s);
                for (word, label) in [("pf", "parent folder (1 = immediate, then /2 ...)"), ("parent-folder", "same as pf"), ("day", "by day"), ("week", "by week"),
                                      ("month", "by month"), ("year", "by year"), ("asc", "oldest / smallest / A first"), ("desc", "newest / biggest first"),
                                      ("s", "order the sections themselves: s/<field>[/asc|desc]"), ("collapse", "start with every section folded")] {
                    if word == "s" && sorted_already { continue; }
                    if word.starts_with(last.as_str()) && !before.iter().any(|t| t == word) {
                        // `s` goes on into its field, so no trailing space
                        out.push((format!("{base}{word}{}", if word == "s" { "/" } else { " " }), label.to_string()));
                    }
                }
            }
        } else {
            let comma = chain.rfind(',').map(|c| c + 1).unwrap_or(0);
            let f = chain[comma..].to_lowercase();
            for name in GROUP_TYPES.iter().copied().chain(["pf"]) {
                if name.contains(f.as_str()) { out.push((format!("{head}{}{name}", &chain[..comma]), "group by".to_string())); }
            }
        }
        return (start, out);
    }
    if let Some(chain) = frag.strip_prefix("/sort/").or_else(|| frag.strip_prefix("/s/")) {
        // `/s/<keys>[/<dir>]`: a sort field after the last comma, or the direction part
        let head = &frag[..frag.len() - chain.len()];
        if let Some((keys, dirp)) = chain.split_once('/') {
            let d = dirp.to_lowercase();
            for (word, full) in [("asc", "ascending"), ("desc", "descending")] {
                if full.starts_with(d.as_str()) { out.push((format!("{head}{keys}/{word} "), "sort direction".to_string())); }
            }
        } else {
            let comma = chain.rfind(',').map(|c| c + 1).unwrap_or(0);
            let f = chain[comma..].to_lowercase();
            for (name, _) in SORT_FIELDS.iter() {
                if name.contains(f.as_str()) { out.push((format!("{head}{}{name}", &chain[..comma]), "sort field".to_string())); }
            }
        }
        return (start, out);
    } else if let Some(body) = frag.strip_prefix("//") {
        // exact tag with a value list: offer the values right away
        if let Some((tag, _)) = TAGS.iter().find(|(t, _)| *t == body) {
            let vals = values_for(tag);
            if !vals.is_empty() {
                for (v, label) in vals {
                    out.push((format!("//{tag} {v} "), label));
                }
                return (start, out);
            }
        }
        // stage 1: the tag name
        for (name, label) in TAGS.iter() {
            if name.starts_with(body) {
                out.push((format!("//{name} "), label.to_string()));
            }
        }
    } else if let Some(tag) = prev.strip_prefix("//").filter(|t| !values_for(t).is_empty()) {
        // stage 2: the value after a tag (substring filter on what the user typed)
        let f = frag.to_lowercase();
        for (v, label) in values_for(tag) {
            if v.to_lowercase().contains(&f) {
                out.push((format!("{v} "), label));
            }
        }
    } else if prev == "/clip" {
        // the text after /clip: earlier photo searches, newest first
        let f = frag.to_lowercase();
        let mut seen = std::collections::HashSet::new();
        for h in history.iter().rev() {
            if let Some(t) = h.trim().strip_prefix("/clip ") {
                let t = t.trim();
                if !t.is_empty() && t.to_lowercase().contains(&f) && seen.insert(t.to_string()) {
                    out.push((format!("{t} "), "earlier /clip search".to_string()));
                }
            }
        }
    }
    (start, out)
}

struct FacePane {
    items: Vec<(String, String)>,
    sel: usize,
    cols: usize,
    scroll_pending: bool,
    prefix: String,
    loading: bool,
    rx: Receiver<Vec<(String, String)>>,
}

fn fetch_faces(seed: u64) -> Vec<(String, String)> {
    let url = format!("{}/faces/pane?n=120&seed={seed}", cfg().server);
    ureq::get(&url)
        .timeout(Duration::from_secs(300))
        .call()
        .ok()
        .and_then(|r| r.into_string().ok())
        .and_then(|b| serde_json::from_str::<serde_json::Value>(&b).ok())
        .and_then(|v| v["faces"].as_array().cloned())
        .map(|fs| fs.iter().filter_map(|f| Some((f["id"].as_str()?.to_string(), f["thumb"].as_str()?.to_string()))).collect())
        .unwrap_or_default()
}

const PATH_PAGE: usize = 200;

struct PathPane {
    start: usize,
    frag: String,
    total: usize,
    pages: HashMap<usize, Vec<String>>,
    pending: HashSet<usize>,
    sel: usize,
    tx: Sender<PathPage>,
    rx: Receiver<PathPage>,
}

struct PathPage {
    frag: String,
    page: usize,
    total: usize,
    items: Vec<String>,
}

/// The //path fragment at the end of the query, and where it starts.
fn path_fragment(q: &str) -> Option<(usize, String)> {
    let idx = q.rfind("//path")?;
    let after = &q[idx + 6..];
    if !after.is_empty() && !after.starts_with(char::is_whitespace) {
        return None;
    }
    let start = idx + 6 + (after.len() - after.trim_start().len());
    let frag = &q[start..];
    if frag.contains("//") || frag.contains(char::is_whitespace) {
        return None;
    }
    Some((start, frag.to_string()))
}

fn request_path_page(p: &mut PathPane, page: usize) {
    if !p.pending.insert(page) {
        return;
    }
    let (tx, frag) = (p.tx.clone(), p.frag.clone());
    std::thread::spawn(move || {
        let (total, items) = ureq::get(&format!("{}/paths", cfg().server))
            .query("q", frag.trim_matches('"'))
            .query("offset", &(page * PATH_PAGE).to_string())
            .query("top", &PATH_PAGE.to_string())
            .timeout(Duration::from_secs(60))
            .call()
            .ok()
            .and_then(|r| r.into_string().ok())
            .and_then(|b| serde_json::from_str::<serde_json::Value>(&b).ok())
            .map(|v| {
                let items = v["items"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                (v["total"].as_u64().unwrap_or(0) as usize, items)
            })
            .unwrap_or((0, Vec::new()));
        let _ = tx.send(PathPage { frag, page, total, items });
    });
}

/// Sortable fields: (name typed in `/s`, server key). The first four are the visible columns.
const SORT_FIELDS: [(&str, &str); 7] = [
    ("name", "name"), ("path", "path"), ("size", "size"), ("date-modified", "date"),
    ("extension", "ext"), ("depth", "depth"), ("pages", "pages"),
];

struct SortSpec {
    /// server keys, primary first; empty when the query has no /s (default: newest first)
    keys: Vec<String>,
    desc: bool,
    explicit: bool,
}

/// A `/s` key -> server keys: the exact name or alias alone, else EVERY field whose name contains it,
/// in alphabetical order of the field names (`/s/pa` = `/s/pages,path`). Empty when it names nothing.
fn resolve_sort_fields(seg: &str) -> Vec<&'static str> {
    let seg = seg.to_lowercase();
    if seg.is_empty() { return Vec::new(); }
    if seg == "dm" || seg == "date" { return vec!["date"]; }
    if let Some(f) = SORT_FIELDS.iter().find(|f| f.0 == seg) { return vec![f.1]; }
    let mut hits: Vec<_> = SORT_FIELDS.iter().filter(|f| f.0.contains(seg.as_str())).collect();
    hits.sort_by_key(|f| f.0);
    hits.into_iter().map(|f| f.1).collect()
}

/// Direction word (query-dsl.md): any non-empty prefix of ascending / descending -> Some(descending?).
fn sort_direction(tok: &str) -> Option<bool> {
    let t = tok.to_lowercase();
    if t.is_empty() { None }
    else if "ascending".starts_with(t.as_str()) { Some(false) }
    else if "descending".starts_with(t.as_str()) { Some(true) }
    else { None }
}

/// Splits `/s` and `/sort` commands out of the query. Returns the rest (what the server
/// sees) and the requested order. A command is `/s key[,key...] [dir]` (keys token, optional direction token;
/// query-dsl.md "Grammar", 2026-11-21) or the legacy glued token `/s/key[,key...][/dir]`: comma-separated keys, optional direction.
/// Each `/s` adds keys (`/s/a /s/b` == `/s/a,b`: a, then b on ties); a key that resolves to
/// nothing makes that whole `/s` inert. One direction for every key. A keyless `/s` is inert.
fn parse_sort(q: &str) -> (String, SortSpec) {
    let owned = tokenize(q);
    let toks: Vec<&str> = owned.iter().map(String::as_str).collect();
    let mut rest: Vec<&str> = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    let mut desc = None;
    let mut explicit = false;
    let mut i = 0;
    while i < toks.len() {
        let t = toks[i];
        i += 1;
        // a `//tag` owns the next token as its value, whatever it looks like (`//path /etc`, `//path /sort`)
        if t.starts_with("//") || t.starts_with("!//") {
            rest.push(t);
            if i < toks.len() { rest.push(toks[i]); i += 1; }
            continue;
        }
        let chain = if let Some(c) = t.strip_prefix("/sort") { c } else if let Some(c) = t.strip_prefix("/s") { c } else { rest.push(t); continue };
        // `/s keys [dir]` (2026-11-21): a bare `/s` takes the next token as its keys (not quoted, `!`-negated or `/`-led) and, after
        // that, a token that is exactly a direction word as the direction. The glued `/s/keys[/dir]` below is the legacy spelling.
        let keys_tok = |x: &str| !x.is_empty() && !x.starts_with(|c| c == '!' || c == '"' || c == '/');
        let parts: Vec<&str> = if chain.is_empty() {
            if i < toks.len() && keys_tok(toks[i]) {
                let mut v = vec![toks[i]];
                i += 1;
                if i < toks.len() && keys_tok(toks[i]) && sort_direction(toks[i]).is_some() { v.push(toks[i]); i += 1; }
                v
            } else { Vec::new() }
        } else if let Some(c) = chain.strip_prefix('/') { c.split('/').collect() } else { rest.push(t); continue };
        if parts.is_empty() || parts.len() > 2 { continue; } // keyless or malformed: inert, takes no argument
        let segs: Vec<Vec<&str>> = parts[0].split(',').filter(|k| !k.is_empty()).map(resolve_sort_fields).collect();
        let dir = match parts.get(1) {
            Some(d) => match sort_direction(d) { Some(x) => Some(x), None => continue },
            None => None,
        };
        if !segs.is_empty() && segs.iter().all(|g| !g.is_empty()) {
            if dir.is_some() { desc = dir; }
            explicit = true;
            for k in segs.into_iter().flatten() {
                if !keys.iter().any(|x| x == k) { keys.push(k.to_string()); }
            }
        }
    }
    let desc_v = desc.unwrap_or(true);   // descending is the default direction; /asc asks for the other way
    if keys.is_empty() { keys.push("date".into()); }
    (rest.join(" "), SortSpec { keys, desc: desc_v, explicit })
}

/// The types a /g key can name in this picker, and the short spellings it accepts.
const GROUP_TYPES: [&str; 7] = ["name", "path", "size", "date-modified", "extension", "depth", "pages"];
const GROUP_ALIASES: [(&str, &str); 3] = [("dm", "date-modified"), ("date", "date-modified"), ("ext", "extension")];

/// Pulls the /g command out of a query (position-independent, so it always acts on whatever the filters kept):
/// -> (the query without it, the parsed command). A /clip or /face value is never read as a command.
fn extract_group_q(q: &str) -> (String, Option<group::Parsed>) {
    let toks = tokenize(q);
    let (rest, parsed) = group::extract_group(&toks, &GROUP_TYPES, &GROUP_ALIASES, &|t| t == "/clip" || t == "/face");
    (rest.join(" "), parsed)
}

fn fts_subsequence(frag: &str, name: &str) -> bool {
    let mut it = name.chars();
    frag.chars().all(|c| it.any(|n| n == c))
}

fn apply(q: &str, start: usize, replacement: &str) -> String {
    format!("{}{}", &q[..start], replacement)
}

#[derive(Deserialize, Default)]
struct FacetsReply {
    #[serde(default)]
    dates: Vec<String>,
    #[serde(default)]
    mimes: Vec<String>,
    #[serde(default)]
    exts: Vec<String>,
    #[serde(default)]
    fts: Vec<String>,
    /// column names /at /rt /ft can name
    #[serde(default)]
    columns: Vec<String>,
    /// one-line description per column (built-ins described, attributes with file count and sample values)
    #[serde(default)]
    column_info: HashMap<String, String>,
}

fn fetch_facets() -> FacetsReply {
    ureq::get(&format!("{}/facets", cfg().server))
        .timeout(Duration::from_secs(5))
        .call()
        .ok()
        .and_then(|r| r.into_string().ok())
        .and_then(|b| serde_json::from_str::<FacetsReply>(&b).ok())
        .unwrap_or_default()
}

/// The server's data version (it changes whenever files appear, change or vanish in the catalog).
/// One entry of the picker's menu for the global menu.
#[derive(Clone)]
struct MenuEntry { id: String, label: String, checked: Option<bool> }

/// The picker's menu for the desktop's global menu (mod+a, ~/.config/hypr/scripts/appmenu-atspi.py). The usual way,
/// an accessible menu bar over AT-SPI, cannot start here: AccessKit's Linux backend waits for the accessibility
/// bus property `ScreenReaderEnabled`, which the installed at-spi2-core no longer has. So the picker serves the
/// menu itself on a unix socket named after its process id, `$XDG_RUNTIME_DIR/appmenu/<pid>.sock`, one JSON line
/// per request: {"cmd":"menu"} -> {"title":..,"items":[{"id","label","checked"}]}, {"cmd":"activate","id":..} -> {"ok":true}.
#[derive(Default)]
struct AppMenu {
    items: std::sync::Mutex<Vec<MenuEntry>>,
    pending: std::sync::Mutex<Vec<String>>,
    ctx: std::sync::Mutex<Option<egui::Context>>,
}

fn appmenu_socket_path() -> PathBuf {
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| format!("/run/user/{}", unsafe { libc_getuid() }));
    PathBuf::from(dir).join("appmenu").join(format!("{}.sock", std::process::id()))
}

extern "C" { #[link_name = "getuid"] fn libc_getuid() -> u32; }

fn serve_appmenu(menu: Arc<AppMenu>) {
    use std::io::{BufRead, BufReader, Read, Write};
    let path = appmenu_socket_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
        let _ = std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    }
    // sockets of pickers that were killed (no chance to clean up) are removed here
    if let Some(dir) = path.parent() {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(pid) = name.strip_suffix(".sock").and_then(|p| p.parse::<u32>().ok()) {
                if !Path::new(&format!("/proc/{pid}")).exists() { let _ = std::fs::remove_file(e.path()); }
            }
        }
    }
    let _ = std::fs::remove_file(&path);
    let Ok(listener) = std::os::unix::net::UnixListener::bind(&path) else { return };
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let menu = menu.clone();
            std::thread::spawn(move || {
                let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                let mut line = String::new();
                if BufReader::new((&conn).take(4096)).read_line(&mut line).is_err() { return; }
                let req: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
                let reply = match req["cmd"].as_str() {
                    Some("menu") => {
                        let items: Vec<serde_json::Value> = menu.items.lock().map(|i| i.iter().map(|e| serde_json::json!({
                            "id": e.id, "label": e.label, "checked": e.checked })).collect()).unwrap_or_default();
                        serde_json::json!({ "title": "Search files", "items": items })
                    }
                    Some("activate") => {
                        if let Some(id) = req["id"].as_str() {
                            if let Ok(mut p) = menu.pending.lock() { p.push(id.to_string()); }
                            if let Ok(c) = menu.ctx.lock() { if let Some(c) = c.as_ref() { c.request_repaint(); } }
                        }
                        serde_json::json!({ "ok": true })
                    }
                    _ => serde_json::json!({ "error": "unknown command" }),
                };
                let mut conn = conn;
                let _ = writeln!(conn, "{reply}");
            });
        }
    });
}

/// View settings, shared with the search server through ~/.config/indexes/picker-settings.json
/// (a verb in the query overrides them for that search: /dotfiles /show-backup[-restic|-btrfs] /hide-backup[-...]).
#[derive(Clone, PartialEq)]
struct Settings {
    /// extensions (comma separated, e.g. ".dat, .rws, //mime directory") left out of every search
    default_exclude: String,
    show_backup_restic: bool,
    show_backup_btrfs: bool,
    /// content searches (/fts, /chroma) include Revit files (rvt rfa rte rft) / AutoCAD drawings
    show_fts_rvt: bool,
    show_fts_dwg: bool,
    /// the /fts preview pane under the results (horizontal split) instead of beside them
    preview_bottom: bool,
}

impl Settings {
    fn path() -> PathBuf {
        PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config/indexes/picker-settings.json")
    }
    fn load() -> Settings {
        let mut s = Settings { default_exclude: ".dat, .rws, //mime directory, /dotfiles".into(), show_backup_restic: false, show_backup_btrfs: false, show_fts_rvt: true, show_fts_dwg: true, preview_bottom: false };
        if let Some(v) = std::fs::read_to_string(Settings::path()).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) {
            if let Some(t) = v["default_exclude"].as_str() { s.default_exclude = t.to_string(); }
            if let Some(b) = v["show_backup_restic"].as_bool() { s.show_backup_restic = b; }
            if let Some(b) = v["show_backup_btrfs"].as_bool() { s.show_backup_btrfs = b; }
            if let Some(b) = v["show_fts_rvt"].as_bool() { s.show_fts_rvt = b; }
            if let Some(b) = v["show_fts_dwg"].as_bool() { s.show_fts_dwg = b; }
            if let Some(b) = v["preview_bottom"].as_bool() { s.preview_bottom = b; }
        }
        s
    }
    fn save(&self, keys: &Keymap) {
        let v = serde_json::json!({
            "default_exclude": self.default_exclude,
            "show_backup_restic": self.show_backup_restic,
            "show_backup_btrfs": self.show_backup_btrfs,
            "show_fts_rvt": self.show_fts_rvt,
            "show_fts_dwg": self.show_fts_dwg,
            "preview_bottom": self.preview_bottom,
            "shortcuts": keys.to_json(),
        });
        let path = Settings::path();
        if let Some(dir) = path.parent() { let _ = std::fs::create_dir_all(dir); }
        let _ = std::fs::write(path, serde_json::to_string_pretty(&v).unwrap_or_default() + "\n");
    }
}

/// Settings > Indexing: the directories to index, shared with the indexers through ~/.config/indexes/index-dirs.json
/// (see catalog/index_dirs.py). `path` is walked for name search; `fts` is content-indexed with the switched-on types.
#[derive(Clone, PartialEq, Default)]
struct IndexDirs {
    path: Vec<String>,
    exclude: Vec<String>,
    fts: Vec<String>,
    bm25: bool,
    chroma: bool,
    clip: bool,
    face: bool,
}

impl IndexDirs {
    fn file() -> PathBuf {
        PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config/indexes/index-dirs.json")
    }
    /// The effective lists and the last run's status, from the search server ((dirs, state, message)).
    fn fetch() -> Option<(IndexDirs, String, String, serde_json::Value)> {
        let body = ureq::get(&format!("{}/index-dirs", cfg().server)).timeout(Duration::from_secs(2)).call().ok()?.into_string().ok()?;
        let v: serde_json::Value = serde_json::from_str(&body).ok()?;
        let list = |x: &serde_json::Value| x.as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect()).unwrap_or_default();
        let f = &v["fts"];
        let d = IndexDirs {
            path: list(&v["path"]), exclude: list(&v["exclude"]), fts: list(&f["dirs"]),
            bm25: f["bm25"].as_bool().unwrap_or(true), chroma: f["chroma"].as_bool().unwrap_or(false),
            clip: f["clip"].as_bool().unwrap_or(false), face: f["face"].as_bool().unwrap_or(false),
        };
        let (st, msg) = (v["status"]["state"].as_str().unwrap_or("idle").to_string(), v["status"]["message"].as_str().unwrap_or("").to_string());
        Some((d, st, msg, v))
    }
    fn save(&self) {
        let v = serde_json::json!({
            "path": self.path,
            "exclude": self.exclude,
            "fts": {"dirs": self.fts, "bm25": self.bm25, "chroma": self.chroma, "clip": self.clip, "face": self.face},
        });
        let path = IndexDirs::file();
        if let Some(dir) = path.parent() { let _ = std::fs::create_dir_all(dir); }
        let _ = std::fs::write(path, serde_json::to_string_pretty(&v).unwrap_or_default() + "\n");
    }
    /// Starts apply_index_dirs.py detached (it outlives the picker; one run at a time). Err = why not.
    fn apply() -> Result<(), String> {
        let home = std::env::var("HOME").unwrap_or_default();
        let out = std::process::Command::new("systemd-run")
            .args(["--user", "--collect", "--quiet", "--unit=apply-index-dirs", "--nice=19", "-p", "IOSchedulingClass=idle", "-p", "CPUQuota=200%",
                   "/usr/bin/python3", &format!("{home}/bin/index/photos/apply_index_dirs.py")])
            .output().map_err(|e| format!("cannot start the indexer: {e}"))?;
        if out.status.success() { Ok(()) } else {
            let msg = String::from_utf8_lossy(&out.stderr);
            Err(if msg.contains("already") || msg.contains("exists") { "an indexing run is already in progress".into() } else { msg.trim().to_string() })
        }
    }
}

/// One editable directory list of Settings > Indexing: a row per directory (red when it does not exist) with a remove
/// button, and a text box with Add. True when the list changed.
fn dir_list_editor(ui: &mut egui::Ui, pal: &Palette, id: &str, hint: &str, dirs: &mut Vec<String>, input: &mut String) -> bool {
    let mut changed = false;
    let mut remove: Option<usize> = None;
    for (i, d) in dirs.iter().enumerate() {
        ui.horizontal(|ui| {
            if ui.small_button("✕").on_hover_text("Remove").clicked() { remove = Some(i); }
            let ok = expand_dir(d).is_dir();
            ui.label(RichText::new(d).monospace().size(11.5).color(if ok { pal.text } else { pal.error }));
            if !ok { ui.label(RichText::new("not found").size(10.0).color(pal.error)); }
        });
    }
    if let Some(i) = remove { dirs.remove(i); changed = true; }
    ui.horizontal(|ui| {
        let resp = ui.add(egui::TextEdit::singleline(input).id_salt(id).hint_text(hint).desired_width(300.0).margin(Margin::symmetric(10, 6)));
        let add = ui.button("Add").clicked() || (resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)));
        if add && !input.trim().is_empty() {
            let d = input.trim().trim_end_matches('/').to_string();
            let d = if d.is_empty() { "/".to_string() } else { d };
            if !dirs.contains(&d) { dirs.push(d); changed = true; }
            input.clear();
        }
    });
    changed
}

/// Settings > Indexing: the content indexes that exist (from the server), as a table with the index types each has.
fn show_indexes(ui: &mut egui::Ui, pal: &Palette, info: &serde_json::Value) {
    let Some(rows) = info["indexes"].as_array() else { return };
    let total: u64 = rows.iter().map(|r| r["bytes"].as_u64().unwrap_or(0)).sum();
    let docs: u64 = rows.iter().map(|r| r["docs"].as_u64().unwrap_or(0)).sum();
    egui::CollapsingHeader::new(RichText::new(format!("Existing content indexes ({}): {} documents, {} on disk", rows.len(), group_digits(docs as usize), human_size(total))).size(12.0))
        .default_open(false).show(ui, |ui| {
        let tick = |b: bool| if b { RichText::new("✓").color(pal.accent) } else { RichText::new("·").color(pal.dim) };
        egui::Grid::new("idx_table").num_columns(7).spacing([10.0, 2.0]).show(ui, |ui| {
            for h in ["index", "BM25", "Chroma", "CLIP pg", "Faces", "docs", "size"] {
                ui.label(RichText::new(h).size(10.0).color(pal.dim));
            }
            ui.end_row();
            for r in rows {
                let roots: Vec<&str> = r["roots"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
                let tip = if roots.is_empty() { "no folders recorded".to_string() } else { roots.join("\n") };
                ui.label(RichText::new(r["name"].as_str().unwrap_or("?")).monospace().size(11.0).color(pal.text)).on_hover_text(tip);
                ui.label(tick(r["bm25"].as_bool().unwrap_or(false)));
                ui.label(tick(r["chroma"].as_bool().unwrap_or(false)));
                ui.label(tick(r["clip_pages"].as_bool().unwrap_or(false)));
                ui.label(tick(r["faces"].as_bool().unwrap_or(false)));
                ui.label(RichText::new(group_digits(r["docs"].as_u64().unwrap_or(0) as usize)).monospace().size(11.0).color(pal.dim));
                ui.label(RichText::new(human_size(r["bytes"].as_u64().unwrap_or(0))).monospace().size(11.0).color(pal.dim));
                ui.end_row();
            }
        });
        ui.label(RichText::new("Hover a name for the folders it covers. CLIP pg = CLIP on large images inside PDFs. Photos (/clip, /face) have their own index, built when the photo folders are indexed by hand.").size(10.0).color(pal.dim));
    });
}

/// Settings > Indexing: what the file-name walk leaves out by itself (config, mount points, hidden-by-default folders).
fn show_config_excludes(ui: &mut egui::Ui, pal: &Palette, info: &serde_json::Value) {
    let c = &info["config_exclude"];
    let list = |k: &str| -> Vec<String> { c[k].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default() };
    let (names, paths, anywhere, mounts, hidden) = (list("names_under_home"), list("paths"), list("anywhere"), list("mounts"), list("hidden_by_default"));
    egui::CollapsingHeader::new(RichText::new(format!("Also left out automatically ({} mount points, {} rules)", mounts.len(), names.len() + paths.len() + anywhere.len())).size(12.0))
        .default_open(false).show(ui, |ui| {
        let line = |ui: &mut egui::Ui, label: &str, items: &[String]| {
            if items.is_empty() { return; }
            ui.label(RichText::new(label).size(10.5).color(pal.dim));
            ui.add(egui::Label::new(RichText::new(items.join("   ")).monospace().size(10.5).color(pal.text)).wrap());
        };
        line(ui, "Folders under your home, by configuration:", &names);
        line(ui, "Absolute paths, by configuration:", &paths);
        line(ui, "Names skipped wherever they occur:", &anywhere);
        line(ui, "Mount points under your home (separate subvolumes, rclone and other FUSE mounts: walked by their own source or not at all):", &mounts);
        line(ui, "Indexed but hidden from results unless the query says otherwise:", &hidden);
    });
}

/// Settings > Indexing: every indexing job with its frequency, last and next run and what its logic is.
fn show_schedule(ui: &mut egui::Ui, pal: &Palette, info: &serde_json::Value) {
    let Some(rows) = info["schedule"].as_array() else { return };
    for r in rows {
        let s = |k: &str| r[k].as_str().unwrap_or("").to_string();
        let running = r["running"].as_bool().unwrap_or(false);
        ui.horizontal(|ui| {
            ui.label(RichText::new(if running { "●" } else { "○" }).size(11.0).color(if running { pal.accent } else { pal.dim }));
            ui.label(RichText::new(s("name")).strong().size(11.5).color(pal.text));
            ui.label(RichText::new(s("when")).size(11.0).color(pal.accent));
        });
        let (last, next) = (s("last"), s("next"));
        let mut when = String::new();
        if !last.is_empty() { when += &format!("last run {last}"); }
        if !next.is_empty() { if !when.is_empty() { when += "  ·  "; } when += &format!("next {next}"); }
        if running { if !when.is_empty() { when += "  ·  "; } when += "running now"; }
        ui.add(egui::Label::new(RichText::new(format!("{} - {}", s("what"), s("logic"))).size(10.5).color(pal.dim)).wrap());
        if !when.is_empty() { ui.label(RichText::new(when).size(10.5).color(pal.dim)); }
        ui.add_space(4.0);
    }
}

/// Expands a typed directory (~ and relative-to-home) for the existence check in the settings window.
fn expand_dir(d: &str) -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    let d = d.trim();
    if d == "~" { PathBuf::from(home) }
    else if let Some(r) = d.strip_prefix("~/") { PathBuf::from(home).join(r) }
    else if d.starts_with('/') { PathBuf::from(d) }
    else { PathBuf::from(home).join(d) }
}

/// A key with modifiers, e.g. Ctrl+Shift+K.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Chord { ctrl: bool, alt: bool, shift: bool, key: Key }

impl Chord {
    fn mods(&self) -> egui::Modifiers {
        egui::Modifiers { alt: self.alt, ctrl: self.ctrl, shift: self.shift, mac_cmd: false, command: false }
    }
    fn label(&self) -> String {
        format!("{}{}{}{}", if self.ctrl { "Ctrl+" } else { "" }, if self.alt { "Alt+" } else { "" },
                if self.shift { "Shift+" } else { "" }, self.key.name())
    }
    fn parse(text: &str) -> Option<Chord> {
        let mut c = Chord { ctrl: false, alt: false, shift: false, key: Key::A };
        let mut key = None;
        for part in text.split('+') {
            match part.trim().to_ascii_lowercase().as_str() {
                "ctrl" => c.ctrl = true,
                "alt" => c.alt = true,
                "shift" => c.shift = true,
                other if !other.is_empty() => key = Key::from_name(part.trim()).or_else(|| Key::ALL.iter().copied().find(|k| k.name().eq_ignore_ascii_case(other))),
                _ => {}
            }
        }
        c.key = key?;
        Some(c)
    }
}

/// The shortcuts that can be rebound: (action id, what it does). Arrows, Enter, Tab, Esc, paging, Delete and
/// Shift+arrows stay fixed.
const ACTIONS: [(&str, &str); 15] = [
    ("settings", "Open settings"),
    ("complete", "Complete (query box; same as Tab)"),
    ("caret_end", "Caret to the end of the query"),
    ("history", "Search history popup"),
    ("next", "Next result (also in popups; from the query box: focus the first result)"),
    ("prev", "Previous result (from the query box: focus the last result)"),
    ("item_prev", "Previous item (also across the grid)"),
    ("item_next", "Next item (also across the grid)"),
    ("reveal", "Show in the file manager"),
    ("properties", "Properties"),
    ("menu", "Context menu"),
    ("copy", "Copy the selection"),
    ("cut", "Cut the selection"),
    ("fold", "Fold / unfold the /group section of the selected result"),
    ("new_window", "Open a new window with the same query"),
];

#[derive(Clone)]
struct Keymap { map: HashMap<String, Vec<Chord>> }

impl Keymap {
    fn defaults() -> Keymap {
        let c = |ctrl, alt, key| Chord { ctrl, alt, shift: false, key };
        let mut map: HashMap<String, Vec<Chord>> = HashMap::new();
        for (act, chords) in [
            ("settings", vec![c(true, false, Key::P)]),
            ("complete", vec![c(true, false, Key::Space)]),
            ("caret_end", vec![c(true, false, Key::E)]),
            ("history", vec![c(true, false, Key::R), c(false, false, Key::F4)]),
            ("next", vec![c(true, false, Key::J)]),
            ("prev", vec![c(true, false, Key::K)]),
            ("item_prev", vec![c(true, false, Key::H)]),
            ("item_next", vec![c(true, false, Key::L)]),
            ("reveal", vec![c(true, false, Key::Enter)]),
            ("properties", vec![c(false, true, Key::Enter)]),
            ("menu", vec![c(false, false, Key::F10)]),
            ("copy", vec![c(true, false, Key::C)]),
            ("cut", vec![c(true, false, Key::X)]),
            ("fold", vec![c(true, false, Key::G)]),
            ("new_window", vec![c(true, false, Key::N)]),
        ] {
            map.insert(act.to_string(), chords);
        }
        Keymap { map }
    }
    /// Defaults overlaid with the "shortcuts" object of the settings file ({"history": ["Ctrl+R", "F4"], ...}).
    fn load() -> Keymap {
        let mut km = Keymap::defaults();
        let v = std::fs::read_to_string(Settings::path()).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
        if let Some(obj) = v.as_ref().and_then(|v| v.get("shortcuts")).and_then(|s| s.as_object()) {
            for (act, list) in obj {
                if let (Some(slot), Some(list)) = (km.map.get_mut(act), list.as_array()) {
                    *slot = list.iter().filter_map(|x| x.as_str()).filter_map(Chord::parse).collect();
                }
            }
        }
        km
    }
    fn to_json(&self) -> serde_json::Value {
        let mut o = serde_json::Map::new();
        for (act, _) in ACTIONS {
            let list: Vec<String> = self.chords(act).iter().map(|c| c.label()).collect();
            o.insert(act.to_string(), serde_json::json!(list));
        }
        serde_json::Value::Object(o)
    }
    fn chords(&self, act: &str) -> &[Chord] {
        self.map.get(act).map(|v| v.as_slice()).unwrap_or(&[])
    }
    /// Consumes every press of any chord bound to `act` this frame; true if there was one.
    fn consume_in(&self, i: &mut egui::InputState, act: &str) -> bool {
        let mut hit = false;
        for c in self.chords(act) {
            if i.consume_key(c.mods(), c.key) { hit = true; }
        }
        hit
    }
    /// True when a chord of `act` was pressed this frame (not consumed).
    fn pressed_in(&self, i: &egui::InputState, act: &str) -> bool {
        self.chords(act).iter().any(|c| {
            i.key_pressed(c.key) && i.modifiers.ctrl == c.ctrl && i.modifiers.alt == c.alt && i.modifiers.shift == c.shift
        })
    }
    fn consume(&self, ui: &mut egui::Ui, act: &str) -> bool {
        ui.input_mut(|i| self.consume_in(i, act))
    }
    /// Which other action already uses this chord.
    fn conflict(&self, chord: Chord, except: &str) -> Option<&'static str> {
        ACTIONS.iter().find(|(a, _)| *a != except && self.chords(a).contains(&chord)).map(|(_, label)| *label)
    }
}

/// Counts and consumes every queued press of the chords bound to `act` this frame (repeats included).
fn take_act(ui: &mut egui::Ui, keys: &Keymap, act: &str) -> usize {
    let mut c = 0;
    while c < 500 && keys.consume(ui, act) {
        c += 1;
    }
    c
}

/// Keys that cannot be rebound (shown in the settings window).
const FIXED_KEYS: [(&str, &str); 12] = [
    ("Alt+D", "focus the search box"),
    ("Tab", "query box: complete; results: back to the query box"),
    ("Up / Down, Ctrl+K / Ctrl+J", "query box: walk the search history (Ctrl+J only once a walk started, else it enters the results); Down also enters the results"),
    ("Arrows", "move through the results; Left / Right also across the grid"),
    ("Shift+arrows", "extend the selection"),
    ("PgUp / PgDn, Home / End", "move through the results"),
    ("Enter", "open the selected file"),
    ("Delete / Shift+Delete", "results list: move the selection to the trash / delete it permanently"),
    ("Ctrl+T / Ctrl+W, Ctrl+Tab / Ctrl+Shift+Tab", "new tab / close tab, next / previous tab"),
    ("Ctrl+A", "select the whole query"),
    ("Esc", "close the menu or dialog, then the window"),
    ("Ctrl+wheel / pinch", "zoom the thumbnails"),
];

fn fetch_ver() -> Option<u64> {
    ureq::get(&format!("{}/ver", cfg().server))
        .timeout(Duration::from_secs(2))
        .call()
        .ok()
        .and_then(|r| r.into_string().ok())
        .and_then(|b| serde_json::from_str::<serde_json::Value>(&b).ok())
        .and_then(|v| v["ver"].as_u64())
}

fn fetch_people() -> Vec<String> {
    ureq::get(&format!("{}/people", cfg().server))
        .timeout(Duration::from_secs(3))
        .call()
        .ok()
        .and_then(|r| r.into_string().ok())
        .and_then(|b| serde_json::from_str::<PeopleReply>(&b).ok())
        .map(|p| p.people)
        .unwrap_or_default()
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        // tooltips (the "#P" header's "number of pages", ...) appear at once instead of after egui's default delay
        cc.egui_ctx.all_styles_mut(|st| st.interaction.tooltip_delay = 0.0);
        let mp = load_palette(&cfg().scheme);
        cc.egui_ctx.all_styles_mut(|st| apply_modern_style(st, &mp));
        let mut fonts = FontDefinitions::default();
        if let Ok(bytes) = std::fs::read(FONT) {
            fonts.font_data.insert("jbmono".into(), std::sync::Arc::new(FontData::from_owned(bytes)));
            for fam in [FontFamily::Proportional, FontFamily::Monospace] {
                fonts.families.entry(fam).or_default().insert(0, "jbmono".into());
            }
        }
        let bold = std::fs::read(FONT_BOLD).ok().map(|b| FontData::from_owned(b)).map(std::sync::Arc::new);
        // without the bold file the matches simply render in the regular face
        let mut bold_chain = fonts.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
        if let Some(b) = bold {
            fonts.font_data.insert("jbmono-bold".into(), b);
            bold_chain.insert(0, "jbmono-bold".to_string()); // regular chain stays behind it for fallback glyphs
        }
        fonts.families.insert(FontFamily::Name("bold".into()), bold_chain);
        cc.egui_ctx.set_fonts(fonts);
        let (tx, rx) = channel();
        let (hq_tx, hq_req) = channel::<String>();
        let (hq_done_tx, hq_rx) = channel::<(String, String)>();
        // one request per message; the server renders in the background and reports when the file is ready
        std::thread::spawn(move || {
            while let Ok(remote) = hq_req.recv() {
                let url = format!("{}/thumb_hq", cfg().server);
                let ready = ureq::get(&url).query("remote", &remote).timeout(Duration::from_secs(20)).call().ok()
                    .and_then(|r| r.into_string().ok())
                    .and_then(|b| serde_json::from_str::<serde_json::Value>(&b).ok())
                    .and_then(|v| if v["ready"].as_bool() == Some(true) { v["thumb"].as_str().map(String::from) } else { None });
                if let Some(path) = ready {
                    let _ = hq_done_tx.send((remote, path));
                }
            }
        });
        let (snip_tx, snip_rx) = channel();
        let (boot_tx, boot_rx) = channel::<Boot>();
        let mut app = Self {
            pal: load_palette(&cfg().scheme),
            query: String::new(),
            last_sent: "\u{0}".into(), // force the first browse request
            last_change: Instant::now() - Duration::from_secs(1),
            ver: Arc::new(AtomicU64::new(0)),
            ver_applied: 0,
            last_input: Instant::now(),
            refreshing: false,
            last_refresh: Instant::now(),
            wake: cc.egui_ctx.clone(),
            settings: Settings::load(),
            settings_open: false,
            snip_sel: String::new(),
            snip_focus: false,
            snip_range: None,
            snip_keep: None,
            snip_key: None,
            idx: IndexDirs::default(),
            idx_loaded: false,
            idx_info: serde_json::Value::Null,
            idx_exclude_input: String::new(),
            idx_path_input: String::new(),
            idx_fts_input: String::new(),
            idx_state: String::new(),
            idx_msg: String::new(),
            idx_polled: Instant::now(),
            appmenu: { let m = Arc::new(AppMenu::default()); serve_appmenu(m.clone()); m },
            keys: Keymap::load(),
            rebind: None,
            rebind_msg: String::new(),
            scheme_mtime: std::fs::metadata(&cfg().scheme).and_then(|m| m.modified()).ok(),
            scheme_check: Instant::now(),
            cursor_end: false,
            seq: 0,
            tx,
            hq_map: HashMap::new(),
            hq_asked: HashMap::new(),
            grid_cols: 1,
            group: None,
            gmeta: Vec::new(),
            gmeta_seq: 0,
            gfull: Vec::new(),
            gvis: Vec::new(),
            grows: Vec::new(),
            gslot_v: Vec::new(),
            gslot_of_v: Vec::new(),
            gcollapsed: Default::default(),
            gseeded: false,
            gfresh: false,
            gnote: String::new(),
            gagg: HashMap::new(),
            gdirs: HashMap::new(),
            server_total: 0,
            pending_fold: None,
            shot_frames: 0,
            hq_tx,
            hq_rx,
            rx,
            snip_tx,
            snip_rx,
            boot_rx,
            boot_tx: boot_tx.clone(),
            people_asked: false,
            snips: HashMap::new(),
            total: 0,
            pages: HashMap::new(),
            pending: HashSet::new(),
            req_q: String::new(),
            req_sort: String::new(),
            req_desc: true,
            selected: 0,
            anchor: None,
            trash_pending: None,
            trash_typed: String::new(),
            trash_perm: false,
            tabs: vec![String::new()],
            tab_cur: 0,
            tab_snaps: vec![None],
            menu_at: None,
            menu_hit: None,
            row_rects: HashMap::new(),
            props: None,
            menu_fresh: false,
            menu_mime: None,
            menu_paths: Vec::new(),
            menu_mixed: false,
            history: load_history(),
            hist_mtime: file_mtime(&history_path()),
            set_mtime: file_mtime(&Settings::path()),
            hist_popup: false,
            hist_pos: None,
            hist_draft: String::new(),
            hist_applied: String::new(),
            hist_sel: 0,
            hist_picked: false,
            last_recorded: String::new(),
            props_mime: String::new(),
            list_focus: false,
            handlers: HashMap::new(),
            status: "connecting to search server…".into(),
            busy: false,
            busy_since: Instant::now(),
            list_off: 0.0,
            textures: HashMap::new(),
            missing: HashSet::new(),
            first_frame: true,
            close_now: false,
            people: Vec::new(),
            facets: FacetsReply::default(),
            col_frac: load_cols(),
            extra_cols: Vec::new(),
            thumb: 16.0, // same as Ctrl+0 (column list)
            results_h: 400.0,
            scroll_pending: false,
            stats: None,
            chord_key: None,
            grid_off: 0.0,
            anchor_v: 0,
            anchor_dy: 0.0,
            sel_header: None,
            view_sig: (0, 0, 0),
            popup: false,
            face_pane: None,
            path_pane: None,
            cands: Vec::new(),
            cand_sel: 0,
            cand_multi: None,
            popup_q: String::new(),
        };
        {   // facets (completion values) a moment after the first query has been sent; people only when /face is typed
            let (tx, w) = (boot_tx, cc.egui_ctx.clone());
            std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(400)); let _ = tx.send(Boot::Facets(fetch_facets())); w.request_repaint(); });
        }
        app.send_query();
        // The server keeps the opening results computed, so they arrive in a few ms: wait for them here and the window's
        // very first frame already lists them. A slow or absent server only delays the window by this much.
        if let Ok(first) = app.rx.recv_timeout(Duration::from_millis(250)) { let _ = app.tx.send(first); }
        let ver = app.ver.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(1));
            if let Some(v) = fetch_ver() { ver.store(v, Ordering::Relaxed); }
        });
        // dev hook: IMAGES_QUERY seeds the query, IMAGES_THUMB the zoom (>= GRID_ZOOM is the grid)
        if let Ok(q) = std::env::var("IMAGES_QUERY") { app.query = q; }
        if let Some(t) = std::env::var("IMAGES_THUMB").ok().and_then(|t| t.parse::<f32>().ok()) { app.thumb = t; }
        app
    }

    /// Keeps the current tab's finished results (not while loading, not for /group layouts).
    fn snap_save(&mut self) {
        let ok = self.group.is_none() && !self.busy && !self.refreshing && self.pending.is_empty() && self.query == self.last_sent;
        self.tab_snaps[self.tab_cur] = if ok {
            Some(TabSnap {
                query: self.query.clone(), req_q: self.req_q.clone(), req_sort: self.req_sort.clone(), req_desc: self.req_desc,
                total: self.total, server_total: self.server_total, pages: self.pages.clone(), stats: self.stats.clone(),
                status: self.status.clone(), selected: self.selected, list_off: self.list_off, ver: self.ver_applied,
            })
        } else { None };
    }

    /// Shows tab `i`'s kept results instead of searching again; false when there are none for its current query.
    fn snap_restore(&mut self, i: usize) -> bool {
        let Some(sn) = self.tab_snaps.get_mut(i).and_then(|s| s.take()) else { return false };
        if sn.query != self.query { return false; }
        self.seq += 1;
        self.group = None;
        self.gmeta_seq = 0;
        self.gnote.clear();
        self.req_q = sn.req_q; self.req_sort = sn.req_sort; self.req_desc = sn.req_desc;
        self.last_sent = sn.query;
        self.total = sn.total; self.server_total = sn.server_total; self.pages = sn.pages; self.stats = sn.stats;
        self.status = sn.status; self.selected = sn.selected.min(sn.total.saturating_sub(1));
        self.list_off = sn.list_off;
        self.pending.clear(); self.busy = false; self.refreshing = false; self.missing.clear();
        self.ver_applied = sn.ver;      // newer catalog than when the tab was left: the live refresh re-runs it in place
        self.scroll_pending = true;
        true
    }

    /// Switch to another search tab (its kept results are shown, else its query is searched again).
    fn tab_switch(&mut self, ctx: &egui::Context, to: usize) {
        if to >= self.tabs.len() || to == self.tab_cur { return; }
        self.snap_save();
        self.tabs[self.tab_cur] = self.query.clone();
        self.tab_cur = to;
        self.query = self.tabs[to].clone();
        self.list_focus = false;
        self.anchor = None;
        self.selected = 0;
        self.sel_header = None;
        self.cursor_end = true;
        self.last_change = Instant::now() - Duration::from_millis(400);
        if !self.snap_restore(to) { self.send_query(); }
        ctx.memory_mut(|m| m.request_focus(egui::Id::new("query")));
    }

    fn tab_new(&mut self, ctx: &egui::Context) {
        self.snap_save();
        self.tabs[self.tab_cur] = self.query.clone();
        self.tabs.insert(self.tab_cur + 1, String::new());
        self.tab_snaps.insert(self.tab_cur + 1, None);
        let to = self.tab_cur + 1;
        self.tab_cur = to;
        self.query.clear();
        self.list_focus = false;
        self.anchor = None;
        self.selected = 0;
        self.sel_header = None;
        self.send_query();
        ctx.memory_mut(|m| m.request_focus(egui::Id::new("query")));
    }

    fn tab_close(&mut self, ctx: &egui::Context, i: usize) {
        if self.tabs.len() < 2 || i >= self.tabs.len() { return; }
        self.snap_save();
        self.tabs[self.tab_cur] = self.query.clone();
        self.tabs.remove(i);
        self.tab_snaps.remove(i);
        let to = if self.tab_cur > i || self.tab_cur >= self.tabs.len() { self.tab_cur.saturating_sub(1).min(self.tabs.len() - 1) } else { self.tab_cur };
        self.query = self.tabs[to].clone();
        self.tab_cur = to;
        self.list_focus = false;
        self.anchor = None;
        self.selected = 0;
        self.sel_header = None;
        self.cursor_end = true;
        if !self.snap_restore(to) { self.send_query(); }
        ctx.memory_mut(|m| m.request_focus(egui::Id::new("query")));
    }

    fn send_query(&mut self) {
        let was_grouped = self.group_active();     // asked before the seq moves on
        self.seq += 1;
        let (rest, sort) = parse_sort(&self.query);
        let (rest, group) = extract_group_q(&rest);
        self.group = group;
        // grouping carries on from one query to the next (typing more): the old layout, folds included, stays up
        // until the new metadata replaces it, so the view does not flash the plain list. Otherwise the plain list
        // shows until the metadata arrives.
        let keep = was_grouped && self.group.is_some();
        self.gmeta_seq = if keep { self.seq } else { 0 };
        self.gfresh = true;
        if !keep { self.gcollapsed.clear(); self.gseeded = false; }
        self.gnote.clear();
        self.req_q = rest;
        self.req_sort = sort.keys.join(",");
        self.req_desc = sort.desc;
        self.last_sent = self.query.clone();
        self.refreshing = false;
        // keep showing the old rows until the new first page arrives (no flicker while typing)
        self.pending.clear();
        if !self.busy { self.busy_since = Instant::now(); }
        self.busy = true;
        self.request_page(0);
        if self.group.is_some() { self.request_meta(); }
    }

    fn request_meta(&mut self) {
        let tx: Sender<Fetch> = self.tx.clone();
        let (seq, q, sort, desc) = (self.seq, self.req_q.clone(), self.req_sort.clone(), self.req_desc);
        let pf: Vec<group::Spec> = self.group.as_ref().map(|g| g.specs.iter().filter(|s| s.bucket == "pf").cloned().collect()).unwrap_or_default();
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let r = fetch_meta(&q, &sort, desc, seq, &pf);
            let _ = tx.send(Fetch { seq, page: META_PAGE, query: q, result: r });
            wake.request_repaint();
        });
    }

    fn group_active(&self) -> bool { self.group.is_some() && self.gmeta_seq != 0 && self.gmeta_seq == self.seq }

    /// The server's index of the row at position `v` of the shown sequence.
    fn sidx(&self, v: usize) -> Option<usize> {
        if self.group_active() { self.grows.get(v).copied() } else { Some(v) }
    }

    /// Builds the group layout from the metadata window and applies the fold state.
    fn rebuild_group(&mut self) {
        let Some(p) = self.group.clone() else { return };
        let today = std::process::Command::new("date").arg("+%F").output().ok()
            .and_then(|o| String::from_utf8(o.stdout).ok()).map(|t| t.trim().to_string()).unwrap_or_default();
        let metas = &self.gmeta;
        let get = |i: usize, name: &str| -> String {
            let h = &metas[i];
            let (_, base) = split_dir(&short_name(&h.remote));
            match name {
                "name" => base,
                "path" => h.remote.clone(),
                "size" => h.size.map(|s| s.to_string()).unwrap_or_default(),
                "date-modified" => h.mtime.clone().unwrap_or_default(),
                "extension" => base.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()).map(|(_, e)| e.to_lowercase()).unwrap_or_default(),
                "depth" => h.remote.matches('/').count().to_string(),
                "pages" => h.pages.map(|n| n.to_string()).unwrap_or_default(),
                _ => String::new(),
            }
        };
        // a folder without a date of its own in the catalog falls back to its newest file
        let mut dirs = self.gdirs.clone();
        for spec in p.specs.iter().filter(|s| s.bucket == "pf") {
            for h in &self.gmeta {
                let (_, label) = group::group_value(spec, &h.remote, &today);
                if let Some(m) = &h.mtime {
                    let e = dirs.entry(label).or_default();
                    if e.is_empty() || m > e { *e = m.clone(); }
                }
            }
        }
        // the server's own date wins over the fallback only where it exists: re-apply it on top
        for (k, v) in &self.gdirs { dirs.insert(k.clone(), v.clone()); }
        self.gfull = group::group_layout(self.gmeta.len(), &p, &get, &today, &|_, label| dirs.get(label).cloned());
        self.compute_agg();
        // /g/.../collapse: this query's sections start folded (live updates later leave the user's folds alone)
        if p.collapse && !self.gseeded {
            self.gseeded = true;
            for e in &self.gfull {
                if let group::Entry::Header { id, .. } = e { self.gcollapsed.insert(id.clone()); }
            }
        }
        self.apply_fold();
    }

    /// Column totals per header: walks the layout once, adding each row to every header that encloses it.
    fn compute_agg(&mut self) {
        let mut agg: HashMap<String, (u64, u64)> = HashMap::new();
        let mut open: Vec<String> = Vec::new();
        for e in &self.gfull {
            match e {
                group::Entry::Header { depth, id, .. } => { open.truncate(*depth); open.push(id.clone()); agg.entry(id.clone()).or_default(); }
                group::Entry::Row(i) => {
                    let h = &self.gmeta[*i];
                    for id in &open {
                        let a = agg.entry(id.clone()).or_default();
                        a.0 += h.size.unwrap_or(0);
                        a.1 += h.pages.unwrap_or(0) as u64;
                    }
                }
            }
        }
        self.gagg = agg;
    }

    /// Recomputes the visible sequence from the layout and the collapsed set.
    fn apply_fold(&mut self) {
        self.gvis = group::group_visible(&self.gfull, &self.gcollapsed);
        self.grows.clear();
        self.gslot_v.clear();
        self.gslot_of_v.clear();
        for (slot, e) in self.gvis.iter().enumerate() {
            match e {
                group::Entry::Header { .. } => self.gslot_v.push(None),
                group::Entry::Row(i) => { self.gslot_v.push(Some(self.grows.len())); self.gslot_of_v.push(slot); self.grows.push(*i); }
            }
        }
        self.total = self.grows.len();
        self.selected = self.selected.min(self.total.saturating_sub(1));
        if let Some(id) = &self.sel_header {
            if self.header_slot(id).is_none() { self.sel_header = None; }
        }
    }

    fn header_slot(&self, id: &str) -> Option<usize> {
        self.gvis.iter().position(|e| matches!(e, group::Entry::Header { id: i, .. } if i == id))
    }

    /// The slot of the shown sequence the cursor is on: the selected header, else the selected row.
    fn sel_slot(&self) -> usize {
        if let Some(s) = self.sel_header.as_deref().and_then(|id| self.header_slot(id)) { return s; }
        self.gslot_of_v.get(self.selected).copied().unwrap_or(0)
    }

    fn is_header(&self, slot: usize) -> bool { matches!(self.gvis.get(slot), Some(group::Entry::Header { .. })) }

    /// Puts the cursor on `slot`: a header is selected as such (the row cursor parks on the nearest row), a row normally.
    fn select_slot(&mut self, slot: usize) {
        match self.gvis.get(slot).cloned() {
            Some(group::Entry::Header { id, .. }) => {
                let near = (slot..self.gvis.len()).find_map(|s| self.gslot_v[s]).or_else(|| (0..slot).rev().find_map(|s| self.gslot_v[s]));
                if let Some(v) = near { self.selected = v; }
                self.anchor = None;
                self.sel_header = Some(id);
                self.scroll_pending = true;
            }
            Some(group::Entry::Row(_)) => { if let Some(v) = self.gslot_v[slot] { self.move_cursor(v, false); } }
            None => {}
        }
    }

    /// Down / Up in a grouped view: like the plain row movement, but the cursor also stops on every section
    /// header it passes (folded sections have no rows, so this is the only way onto them).
    fn nav_step(&mut self, down: bool, cols: usize, grid: bool) {
        let len = self.gvis.len();
        if len == 0 { return; }
        if self.sel_header.is_none() && self.total == 0 { self.select_slot(if down { 0 } else { len - 1 }); return; }
        let s = self.sel_slot();
        if self.sel_header.is_some() {
            let t = if down { s + 1 } else { s.wrapping_sub(1) };
            if t < len { self.select_slot(t); }
            return;
        }
        let v = self.selected;
        let nv = if grid && cols > 1 { self.vstep(v, if down { 1 } else { -1 }, cols) }
            else if down { (v + 1).min(self.total - 1) } else { v.saturating_sub(1) };
        let ns = self.gslot_of_v.get(nv).copied().unwrap_or(s);
        let hdr = if down {
            (s + 1..if nv == v { len } else { ns }).find(|&x| self.is_header(x))
        } else {
            (if nv == v { 0 } else { ns + 1 }..s).rev().find(|&x| self.is_header(x))
        };
        if let Some(h) = hdr { self.select_slot(h); }
        else if nv != v { self.move_cursor(nv, false); }
    }

    /// Left / Ctrl+H: from a row, up to its section header; from an open header, fold it; from a folded one, up to the parent.
    fn nav_left(&mut self) {
        if let Some(id) = self.sel_header.clone() {
            if !self.gcollapsed.contains(&id) { self.toggle_group(&id); return; }
            let Some(s) = self.header_slot(&id) else { return };
            let depth = match &self.gvis[s] { group::Entry::Header { depth, .. } => *depth, _ => 0 };
            if let Some(p) = (0..s).rev().find(|&x| matches!(&self.gvis[x], group::Entry::Header { depth: d, .. } if *d < depth)) { self.select_slot(p); }
        } else if let Some(&slot) = self.gslot_of_v.get(self.selected) {
            if let Some(h) = (0..slot).rev().find(|&x| self.is_header(x)) { self.select_slot(h); }
        }
    }

    /// Right / Ctrl+L on a header: unfold it if folded, then step into its first entry.
    fn nav_right(&mut self) {
        let Some(id) = self.sel_header.clone() else { return };
        if self.gcollapsed.contains(&id) { self.toggle_group(&id); }
        let Some(s) = self.header_slot(&id) else { return };
        let depth = match &self.gvis[s] { group::Entry::Header { depth, .. } => *depth, _ => 0 };
        let inside = match self.gvis.get(s + 1) {
            Some(group::Entry::Header { depth: d, .. }) => *d > depth,
            Some(group::Entry::Row(_)) => true,
            None => false,
        };
        if inside { self.select_slot(s + 1); }
    }

    /// True when the selected row is in the first column of its run of rows (the grid's Left goes up a level there).
    fn at_run_col0(&self, cols: usize) -> bool {
        let mut start = self.selected;
        while start > 0 && !self.run_break(start) { start -= 1; }
        (self.selected - start) % cols == 0
    }

    /// Fold or unfold the group header `id`. The cursor stays on its row, or moves to the nearest row when
    /// the one it was on has just been folded away.
    fn toggle_group(&mut self, id: &str) {
        let cur_server = self.grows.get(self.selected).copied();
        if !self.gcollapsed.remove(id) { self.gcollapsed.insert(id.to_string()); }
        let slot_before = self.gslot_of_v.get(self.selected).copied().unwrap_or(0);
        self.apply_fold();
        self.anchor = None;
        match cur_server.and_then(|i| self.grows.iter().position(|x| *x == i)) {
            Some(v) => self.selected = v,
            None => {
                // the cursor's group folded: land on the first row after where it was
                let after = self.gvis.iter().take(slot_before.min(self.gvis.len())).filter(|e| matches!(e, group::Entry::Row(_))).count();
                self.selected = after.min(self.total.saturating_sub(1));
            }
        }
        self.scroll_pending = true;
    }

    /// Moves `steps` grid lines (negative = up) from the row at `v` in a grouped grid: within a group the cell
    /// directly above / below, crossing into the neighbouring group's last / first line at the same column.
    fn vstep(&self, v: usize, steps: i64, cols: usize) -> usize {
        // runs of consecutive rows (one per group that has rows directly under its header)
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for sv in self.gslot_v.iter().flatten() {
            match runs.last_mut() {
                Some((s, n)) if *s + *n == *sv && !self.run_break(*sv) => *n += 1,
                _ => runs.push((*sv, 1)),
            }
        }
        let Some(mut r) = runs.iter().position(|(s, n)| v >= *s && v < *s + *n) else { return v };
        let col = (v - runs[r].0) % cols;
        let mut row = ((v - runs[r].0) / cols) as i64;
        for _ in 0..steps.abs() {
            let rows_in = (runs[r].1 as i64 + cols as i64 - 1) / cols as i64;
            if steps > 0 {
                if row + 1 < rows_in { row += 1 } else if r + 1 < runs.len() { r += 1; row = 0 } else { break }
            } else if row > 0 { row -= 1 } else if r > 0 { r -= 1; row = (runs[r].1 as i64 + cols as i64 - 1) / cols as i64 - 1 } else { break }
        }
        let (s, n) = runs[r];
        (s + row as usize * cols + col).min(s + n - 1)
    }

    /// True when a header sits between row `v - 1` and row `v` in the shown sequence.
    fn run_break(&self, v: usize) -> bool {
        match (self.gslot_of_v.get(v), v.checked_sub(1).and_then(|p| self.gslot_of_v.get(p))) {
            (Some(a), Some(b)) => *a != *b + 1,
            _ => true,
        }
    }

    /// The group header (id) the row at position `v` sits under, innermost.
    fn group_of(&self, v: usize) -> Option<String> {
        let slot = *self.gslot_of_v.get(v)?;
        self.gvis[..slot].iter().rev().find_map(|e| match e { group::Entry::Header { id, .. } => Some(id.clone()), _ => None })
    }

    /// Re-run the current query without disturbing what is on screen: every loaded page is fetched again and
    /// replaced when its reply arrives (a plain send_query clears all pages, leaving blank rows below the top).
    fn refresh_in_place(&mut self) {
        let grouped = self.group_active();      // asked before the seq moves on, or the layout would look stale
        self.seq += 1;
        self.refreshing = true;
        self.last_refresh = Instant::now();
        if grouped { self.gmeta_seq = self.seq; }     // keep the layout up while the new window loads
        if self.group.is_some() { self.request_meta(); }
        self.pending.clear();
        let mut pages: Vec<usize> = self.pages.keys().copied().collect();
        if !pages.contains(&0) { pages.push(0); }      // page 0 carries the totals, stats and status line
        for p in pages { self.request_page(p); }
    }

    /// Publishes the picker's menu for the global menu (mod+a) and runs what it picks: the entries are refreshed here
    /// every frame, and activations that arrived on the menu socket (see AppMenu) are carried out on this thread.
    fn sync_appmenu(&mut self, ctx: &egui::Context) {
        if self.appmenu.ctx.lock().map(|c| c.is_none()).unwrap_or(false) {
            *self.appmenu.ctx.lock().unwrap() = Some(ctx.clone());
        }
        let settings_key = self.keys.chords("settings").first().map(|c| c.label()).unwrap_or_default();
        let entry = |id: &str, label: String, checked: Option<bool>| MenuEntry { id: id.into(), label, checked };
        if let Ok(mut items) = self.appmenu.items.lock() {
            *items = vec![
                entry("settings", format!("Settings… ({settings_key})"), None),
                entry("restic", "Show restic backups".into(), Some(self.settings.show_backup_restic)),
                entry("btrfs", "Show btrfs snapshots".into(), Some(self.settings.show_backup_btrfs)),
                entry("rvt", "Search inside Revit files".into(), Some(self.settings.show_fts_rvt)),
                entry("dwg", "Search inside AutoCAD drawings".into(), Some(self.settings.show_fts_dwg)),
            ];
        }
        let pending: Vec<String> = self.appmenu.pending.lock().map(|mut p| std::mem::take(&mut *p)).unwrap_or_default();
        for id in pending {
            match id.as_str() {
                "settings" => self.settings_open = true,
                "restic" | "btrfs" | "rvt" | "dwg" => {
                    match id.as_str() {
                        "restic" => self.settings.show_backup_restic = !self.settings.show_backup_restic,
                        "btrfs" => self.settings.show_backup_btrfs = !self.settings.show_backup_btrfs,
                        "rvt" => self.settings.show_fts_rvt = !self.settings.show_fts_rvt,
                        _ => self.settings.show_fts_dwg = !self.settings.show_fts_dwg,
                    }
                    self.settings.save(&self.keys);
                    self.send_query();
                }
                _ => {}
            }
        }
    }

    fn request_page(&mut self, page: usize) {
        if !self.pending.insert(page) && page != 0 { return; }
        let tx: Sender<Fetch> = self.tx.clone();
        let (seq, q, sort, desc) = (self.seq, self.req_q.clone(), self.req_sort.clone(), self.req_desc);
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let r = fetch_page(&q, &sort, desc, page, seq);
            let _ = tx.send(Fetch { seq, page, query: q, result: r });
            wake.request_repaint();                 // draw the reply now, not at the next 120 ms tick
        });
    }

    /// Requests the pages that cover rows lo..hi, skipping ones already fetched or in flight.
    fn ensure_rows(&mut self, lo: usize, hi: usize) {
        if self.total == 0 || self.busy { return; }
        let hi = hi.min(self.total - 1);
        if lo > hi { return; }
        if self.group_active() {
            for v in lo..=hi {
                let Some(i) = self.sidx(v) else { continue };
                let page = i / PAGE;
                if !self.pages.contains_key(&page) && !self.pending.contains(&page) { self.request_page(page); }
            }
            return;
        }
        for page in lo / PAGE..=hi / PAGE {
            if !self.pages.contains_key(&page) && !self.pending.contains(&page) {
                self.request_page(page);
            }
        }
    }

    fn hit(&self, v: usize) -> Option<&Hit> {
        let i = self.sidx(v)?;
        // a grouped row whose page has not arrived yet is shown from the metadata window (no thumbnail)
        self.pages.get(&(i / PAGE)).and_then(|p| p.get(i % PAGE)).or_else(|| if self.group_active() { self.gmeta.get(i) } else { None })
    }

    /// A row by index, fetching its page right away when it is not loaded yet.
    fn hit_now(&mut self, i: usize) -> Option<Hit> {
        if i >= self.total { return None; }
        let si = self.sidx(i)?;
        if self.pages.get(&(si / PAGE)).and_then(|p| p.get(si % PAGE)).is_none() {
            let page = si / PAGE;
            let rows = fetch_page(&self.req_q, &self.req_sort, self.req_desc, page, self.seq).ok()?.results;
            self.pages.insert(page, rows);
        }
        self.pages.get(&(si / PAGE)).and_then(|p| p.get(si % PAGE)).cloned()
    }

    fn drain(&mut self) {
        if !self.people_asked && self.query.contains("/face") {
            self.people_asked = true;
            let (tx, w) = (self.boot_tx.clone(), self.wake.clone());
            std::thread::spawn(move || { let _ = tx.send(Boot::People(fetch_people())); w.request_repaint(); });
        }
        while let Ok(b) = self.boot_rx.try_recv() {
            match b { Boot::People(p) => self.people = p, Boot::Facets(f) => self.facets = f }
        }
        while let Ok((remote, path)) = self.hq_rx.try_recv() {
            self.hq_map.insert(remote, path);
        }
        while let Ok((remote, q, r)) = self.snip_rx.try_recv() {
            self.snips.insert((remote, q), match r { Ok(v) => SnipState::Done(v), Err(e) => SnipState::Failed(e) });
        }
        while let Ok(f) = self.rx.try_recv() {
            if f.seq != self.seq { continue; } // stale: a newer query was already sent
            if f.page == META_PAGE {
                if let Ok(r) = f.result {
                    self.gnote = if r.count > r.results.len() {
                        format!("grouped the first {} of {} matches", group_digits(r.results.len()), group_digits(r.count))
                    } else { String::new() };
                    self.gmeta = r.results;
                    self.gdirs = r.dirs;
                    self.gmeta_seq = self.seq;
                    if self.gfresh { self.gfresh = false; self.gcollapsed.clear(); self.gseeded = false; }
                    self.rebuild_group();
                    self.scroll_pending = true;
                }
                continue;
            }
            self.pending.remove(&f.page);
            match f.result {
                Ok(r) => {
                    self.server_total = r.count;
                    if !self.group_active() { self.total = r.count; }
                    if f.page == 0 { self.extra_cols = r.columns.iter().filter(|c| !matches!(c.as_str(), "name" | "path" | "size" | "pages" | "date")).cloned().collect(); self.stats = r.stats.clone(); if !self.refreshing { self.pages.clear(); } }
                    // page counts the metadata window did not have yet (PDFs counted since) join the group totals
                    let mut counted = false;
                    if self.group_active() {
                        for (k, h) in r.results.iter().enumerate() {
                            if let (Some(m), Some(n)) = (self.gmeta.get_mut(f.page * PAGE + k), h.pages) {
                                if m.remote == h.remote && m.pages != Some(n) { m.pages = Some(n); counted = true; }
                            }
                        }
                    }
                    self.pages.insert(f.page, r.results);
                    if counted { self.compute_agg(); }
                    self.selected = self.selected.min(self.total.saturating_sub(1));
                    if f.page == 0 {
                        self.busy = false;
                        self.missing.clear();
                        self.status = if !r.errors.is_empty() {
                            r.errors.join("; ")
                        } else if f.query.is_empty() {
                            format!("newest {} photos", self.total)
                        } else {
                            format!("{} matches", r.count)
                        };
                    }
                }
                Err(e) => {
                    if f.page == 0 { self.busy = false; self.status = e; }
                }
            }
        }
        if self.refreshing && self.pending.is_empty() {
            self.refreshing = false;
            let total = self.server_total;
            self.pages.retain(|p, _| p * PAGE < total.max(1));     // the list may have shrunk
        }
    }

    /// Indices of all selected rows (the cursor alone when there is no range).
    fn selection(&self) -> Vec<usize> {
        match self.anchor {
            Some(a) => {
                let (lo, hi) = (a.min(self.selected), a.max(self.selected));
                (lo..=hi).filter(|i| *i < self.total).collect()
            }
            None => vec![self.selected],
        }
    }

    fn in_selection(&self, idx: usize) -> bool {
        if self.sel_header.is_some() { return false; }
        match self.anchor {
            Some(a) => idx >= a.min(self.selected) && idx <= a.max(self.selected),
            None => idx == self.selected,
        }
    }

    /// Move the cursor; with `extend` the range grows from the anchor, otherwise it collapses.
    fn move_cursor(&mut self, to: usize, extend: bool) {
        self.scroll_pending = true;
        self.sel_header = None;
        if extend {
            if self.anchor.is_none() { self.anchor = Some(self.selected); }
        } else {
            self.anchor = None;
        }
        self.selected = to;
    }

    /// History entries matching the current search text, most recent first.
    fn hist_matches(&self) -> Vec<String> {
        let needle = normalize_query(&self.query);
        if needle.is_empty() {
            return self.history.iter().rev().take(10).cloned().collect();
        }
        // entries that contain the typed text as it is come first (newest first), then the looser subsequence matches:
        // typing "/fts" must put the searches that really have "/fts" in them above the ones that merely contain / f t s in order
        let low = needle.to_lowercase();
        let mut out: Vec<String> = self.history.iter().rev()
            .filter(|h| h.to_lowercase().contains(&low))
            .take(10).cloned().collect();
        if out.len() < 10 {
            for h in self.history.iter().rev() {
                if out.len() >= 10 { break; }
                if !out.contains(h) && fuzzy_match(h, &needle) { out.push(h.clone()); }
            }
        }
        out
    }

    /// The unfinished remainder of the newest history entry that starts with the current text.
    fn suggestion(&self) -> String {
        if self.query.trim().is_empty() { return String::new(); }
        self.history.iter().rev()
            .find(|h| h.len() > self.query.len() && h.starts_with(&self.query))
            .map(|h| h[self.query.len()..].to_string())
            .unwrap_or_default()
    }

    /// Adds the current query to the history (see the DSL spec: recorded on accept / movement, not per keystroke).
    fn record_history(&mut self) {
        let q = normalize_query(&self.query);
        if q.is_empty() || q == self.last_recorded { return; }
        self.last_recorded = q.clone();
        // the file is shared by every window: merge into what is on disk now (not into this window's older copy),
        // write it atomically, and take the merged list as our own
        let _lock = HistoryLock::acquire();
        let mut merged = load_history();
        merged.retain(|h| h != &q);
        merged.push(q);
        let tmp = history_path().with_extension("txt.tmp");
        if std::fs::write(&tmp, merged.join("\n") + "\n").is_ok() { let _ = std::fs::rename(&tmp, history_path()); }
        self.history = merged;
        self.hist_mtime = file_mtime(&history_path());
    }

    /// Picks up what other windows wrote to the shared files: the search history (unless a walk through it is in
    /// progress), and the settings / shortcuts (unless the settings window is open here).
    fn sync_shared(&mut self) {
        let m = file_mtime(&history_path());
        if m != self.hist_mtime && self.hist_pos.is_none() && !self.hist_popup {
            self.history = load_history();
            self.hist_mtime = m;
        }
        let m = file_mtime(&Settings::path());
        if m != self.set_mtime && !self.settings_open && self.rebind.is_none() {
            self.set_mtime = m;
            let new = Settings::load();
            self.keys = Keymap::load();
            if new != self.settings {
                self.settings = new;
                self.send_query();
            }
        }
    }

    /// Ctrl+N: another window of this program, opened on the same query and zoom.
    fn spawn_window(&mut self) {
        use std::os::unix::process::CommandExt;
        let Ok(exe) = std::env::current_exe() else { return };
        // a rebuilt binary leaves /proc/self/exe pointing at "<path> (deleted)": the new file sits at the plain path
        let exe = PathBuf::from(exe.to_string_lossy().trim_end_matches(" (deleted)"));
        let r = std::process::Command::new(exe)
            .env("IMAGES_QUERY", &self.query)
            .env("IMAGES_THUMB", self.thumb.to_string())
            .env_remove("IMAGES_SHOT")
            .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
            .process_group(0)       // its own group, so it outlives this window
            .spawn();
        if let Err(e) = r { self.status = format!("new window failed: {e}"); }
    }

    /// Delete key: stage the selected trashable files for the confirmation dialog.
    fn request_trash(&mut self, permanent: bool) {
        let mut files = Vec::new();
        let mut skipped = 0usize;
        for i in self.selection() {
            let Some(h) = self.hit_now(i) else { continue };
            match trashable(&h.remote) {
                Some(f) => files.push(f),
                None => skipped += 1,
            }
        }
        if files.is_empty() {
            self.status = format!("nothing to trash in the selection ({skipped} not eligible: remote or directory)");
            return;
        }
        self.trash_typed.clear();
        self.trash_perm = permanent;
        self.trash_pending = Some(files);
    }

    fn do_trash(&mut self, files: Vec<(PathBuf, u64)>) {
        let mut ok = 0usize;
        let mut failed = Vec::new();
        for (p, _) in &files {
            // re-check at the moment of deletion: the file may have changed since the dialog
            if trashable(&p.to_string_lossy()).is_none() {
                failed.push(p.display().to_string());
                continue;
            }
            let done = if self.trash_perm { std::fs::remove_file(p).is_ok() }
                else { std::process::Command::new("gio").arg("trash").arg(p).status().map_or(false, |st| st.success()) };
            if done { ok += 1 } else { failed.push(p.display().to_string()) }
        }
        self.anchor = None;
        self.send_query();
        self.status = if failed.is_empty() {
            format!("{} {ok} file(s)", if self.trash_perm { "deleted" } else { "trashed" })
        } else {
            format!("{} {ok} file(s); {} failed: {}", if self.trash_perm { "deleted" } else { "trashed" }, failed.len(), failed.join(", "))
        };
    }

    fn open_hit(&mut self, idx: usize) {
        let Some(h) = self.hit_now(idx) else { return };
        let local = local_path(&h.remote);
        if local.exists() {
            std::thread::spawn(move || {
                let _ = std::process::Command::new("xdg-open").arg(&local).status();
            });
        } else {
            // remote result that is not on the mount: fetch to /tmp first
            let name = h.remote.rsplit('/').next().unwrap_or("file").to_string();
            let dst = format!("/tmp/images-open-{name}");
            std::thread::spawn(move || {
                let _ = std::process::Command::new("sh").arg("-c")
                    .arg(format!("rclone cat '{}' > '{}' && xdg-open '{}'", h.remote, dst, dst)).status();
            });
        }
    }

    /// Opens the context menu for one hit; the mime type is looked up once here, not per frame.
    fn open_menu(&mut self, at: egui::Pos2, hit: usize) {
        let sel = self.selection();
        self.menu_paths = if sel.len() > 1 && sel.contains(&hit) {
            sel.into_iter().filter_map(|i| self.hit_now(i)).map(|h| local_path(&h.remote)).filter(|p| p.exists()).collect()
        } else {
            self.hit_now(hit).map(|h| local_path(&h.remote)).filter(|p| p.exists()).into_iter().collect()
        };
        self.menu_mime = self.hit_now(hit)
            .map(|h| local_path(&h.remote))
            .filter(|p| p.exists())
            .map(|p| mime_of(&p));
        self.menu_mixed = self.menu_paths.len() > 1
            && self.menu_paths.iter().any(|p| Some(mime_of(p)) != self.menu_mime);
        if let Some(m) = self.menu_mime.clone() {
            self.handlers.entry(m.clone()).or_insert_with(|| handlers_for(&m));
        }
        self.menu_at = Some(at);
        self.menu_hit = Some(hit);
    }

    /// Opens the properties panel for one hit; the mime type is looked up once here.
    fn open_props(&mut self, idx: usize) {
        self.props_mime = self.hit_now(idx).map(|h| {
            let l = local_path(&h.remote);
            if l.exists() { mime_of(&l) } else { "not available locally".into() }
        }).unwrap_or_default();
        self.props = Some(idx);
    }

    fn open_selected(&mut self) {
        let sel = self.selection();
        if sel.len() > 1 {
            let paths: Vec<PathBuf> = sel.into_iter().filter_map(|i| self.hit_now(i))
                .map(|h| local_path(&h.remote)).filter(|p| p.exists()).collect();
            if paths.len() > 1 {
                self.status = format!("opening {} files in one window group", paths.len());
                std::thread::spawn(move || {
                    let home = std::env::var("HOME").unwrap_or_default();
                    let _ = std::process::Command::new(format!("{home}/bin/group-open")).args(&paths).status();
                });
                return;
            }
        }
        self.open_hit(self.selected);
    }

    /// Clicking a header writes `/s <field>` into the query (replacing any /s there):
    /// the same primary column flips the direction, another column sorts ascending.
    fn set_sort(&mut self, key: &str) {
        let (rest, cur) = parse_sort(&self.query);
        // descending is the default direction: a click on the primary column flips it to /asc and back
        let desc = !(cur.explicit && cur.keys.first().map(String::as_str) == Some(key) && cur.desc);
        let field = SORT_FIELDS.iter().find(|f| f.1 == key).map(|f| f.0).unwrap_or(key);
        let mut q = rest;
        if !q.is_empty() { q.push(' '); }
        q.push_str(&format!("/s {field}{}", if desc { "" } else { " asc" }));
        self.query = q;
        self.send_query();
        self.save_sort();
    }

    /// Writes the column proportions, so they come back next time the app opens.
    fn save_sort(&self) {
        let _ = std::fs::create_dir_all(PathBuf::from(&cfg().data_dir));
        let body = serde_json::json!({"cols": self.col_frac});
        let _ = std::fs::write(sort_path(), body.to_string());
    }

    /// Right-hand pane for /fts results: Recoll's snippets of the highlighted file, matches in bold.
    fn preview_pane(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        let Some(hit) = self.hit(self.selected).cloned() else { return };
        let key = (hit.remote.clone(), self.req_q.clone());
        if !self.snips.contains_key(&key) {
            self.snips.insert(key.clone(), SnipState::Loading);
            let tx = self.snip_tx.clone();
            let (remote, q) = key.clone();
            std::thread::spawn(move || {
                let r = fetch_snippets(&remote, &q);
                let _ = tx.send((remote, q, r));
            });
        }
        if self.snip_key.as_ref() != Some(&key) {      // another file or query: the remembered selection no longer applies
            self.snip_key = Some(key.clone());
            self.snip_range = None;
            self.snip_sel.clear();
        }
        let bold = FontFamily::Name("bold".into());
        let frame = egui::Frame::new().fill(pal.bg).stroke(Stroke::new(1.0, pal.border)).inner_margin(Margin::symmetric(8, 3));
        let panel = if self.settings.preview_bottom {
            egui::Panel::bottom("preview").resizable(true).default_size(220.0).size_range(90.0..=700.0)
        } else {
            egui::Panel::right("preview").resizable(true).default_size(340.0).size_range(200.0..=900.0)
        };
        let mut focus = false;
        let mut sel_now: Option<String> = None;
        let mut range_now: Option<(usize, egui::text::CCursorRange)> = None;
        let mut keep_now: Option<usize> = None;
        let (saved_range, keep_prev) = (self.snip_range, self.snip_keep);
        panel.frame(frame)
            .show_inside(ui, |ui| {
                let name = hit.remote.rsplit('/').next().unwrap_or(&hit.remote);
                let dir = split_dir(&hit.remote).0;
                ui.add(egui::Label::new(RichText::new(name).color(pal.accent).size(13.0).family(bold.clone())).wrap());
                ui.add(egui::Label::new(RichText::new(dir).color(pal.dim).size(10.0)).wrap());
                ui.add_space(8.0);
                match self.snips.get(&key) {
                    None | Some(SnipState::Loading) => { ui.label(RichText::new("loading…").color(pal.dim).size(11.0)); }
                    Some(SnipState::Failed(e)) => { ui.label(RichText::new(e).color(pal.error).size(11.0)); }
                    Some(SnipState::Done(v)) if v.is_empty() => {
                        ui.label(RichText::new("no matching passages").color(pal.dim).size(11.0));
                    }
                    Some(SnipState::Done(v)) => {
                        let remembered = self.snip_sel.clone();
                        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                            for (n, sn) in v.iter().enumerate() {
                                if let Some(p) = sn.page {
                                    ui.label(RichText::new(format!("page {p}")).color(pal.dim).size(10.0));
                                }
                                // a read-only text box instead of a label: its text can be selected with the mouse, Ctrl+C copies the
                                // selection, and the right-click menu has Copy
                                let mut buf: &str = &sn.text;
                                let ranges = sn.ranges.clone();
                                let (bold2, text_col, hl_col) = (bold.clone(), pal.text, pal.accent);
                                let mut layouter = move |ui: &egui::Ui, text: &dyn egui::TextBuffer, wrap: f32| {
                                    let text = text.as_str();
                                    let plain = egui::TextFormat::simple(egui::FontId::proportional(12.0), text_col);
                                    let hl = egui::TextFormat::simple(egui::FontId::new(12.0, bold2.clone()), hl_col);
                                    let mut job = egui::text::LayoutJob::default();
                                    job.wrap.max_width = wrap;
                                    let mut pos = 0;
                                    for &(s, e) in &ranges {
                                        if s < pos || e > text.len() || !text.is_char_boundary(s) || !text.is_char_boundary(e) { continue; }
                                        job.append(&text[pos..s], 0.0, plain.clone());
                                        job.append(&text[s..e], 0.0, hl.clone());
                                        pos = e;
                                    }
                                    job.append(&text[pos..], 0.0, plain);
                                    ui.painter().layout_job(job)
                                };
                                let out = egui::TextEdit::multiline(&mut buf)
                                    .id_salt(("snippet", n))
                                    .frame(egui::Frame::NONE)
                                    .desired_width(f32::INFINITY)
                                    .desired_rows(1)
                                    .layouter(&mut layouter)
                                    .show(ui);
                                // Right-click must not lose the selection: the press would move the caret and the menu click would take the
                                // focus (a selection is only drawn while the box has focus), so while the button is held, the menu is
                                // open (and one frame after) the selection that was there is put back and the focus kept.
                                let held = ui.input(|i| i.pointer.button_down(egui::PointerButton::Secondary))
                                    && (out.response.hovered() || keep_prev == Some(n));
                                let menu_open = out.response.context_menu_opened();
                                let keeping = menu_open || held || keep_prev == Some(n);
                                let mut active: Option<egui::text::CCursorRange> = None;
                                if keeping {
                                    if let Some((m, r)) = saved_range.filter(|(m, _)| *m == n) {
                                        let _ = m;
                                        let id = out.response.id;
                                        let mut st = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
                                        st.cursor.set_char_range(Some(r));
                                        st.store(ui.ctx(), id);
                                        ui.memory_mut(|m| m.request_focus(id));
                                        focus = true;
                                        active = Some(r);
                                    }
                                    if menu_open || held { keep_now = Some(n); }
                                } else if out.response.has_focus() {
                                    focus = true;
                                    active = out.cursor_range.filter(|r| r.primary.index != r.secondary.index);
                                }
                                if let Some(r) = active {
                                    let (a, b): (usize, usize) = (r.primary.index.min(r.secondary.index).into(), r.primary.index.max(r.secondary.index).into());
                                    if b > a {
                                        sel_now = Some(sn.text.chars().skip(a).take(b - a).collect());
                                        range_now = Some((n, r));
                                    }
                                }
                                let whole = sn.text.clone();
                                let chosen = sel_now.clone().unwrap_or_else(|| remembered.clone());
                                out.response.context_menu(|ui| {
                                    let has = !chosen.is_empty() && whole.contains(chosen.as_str());
                                    if ui.button(if has { "Copy" } else { "Copy passage" }).clicked() {
                                        ui.ctx().copy_text(if has { chosen.clone() } else { whole.clone() });
                                        ui.close();
                                    }
                                });
                                ui.add_space(10.0);
                            }
                        });
                    }
                }
            });
        self.snip_focus = focus;
        self.snip_keep = keep_now;
        if let Some(t) = sel_now { self.snip_sel = t; }
        if range_now.is_some() { self.snip_range = range_now; }
    }

    /// Thumbnail grid for zoomed-in views: square cells with name, path, size and date under each.
    /// Only the rows on screen are laid out; the others are fetched as they come into view.
    /// One thumbnail cell of the grid: image, name, and the path / size / date lines under it.
    fn grid_cell(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, idx: usize, t: f32, text_h: f32,
                 clicked: &mut Option<(usize, bool)>, dbl: &mut bool, right: &mut Option<(usize, egui::Pos2)>) {
        let pal = self.pal;
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(t, t + text_h), egui::Sense::click());
        let Some(h) = self.hit(idx).cloned() else {
            ui.painter().rect_filled(egui::Rect::from_min_size(rect.min, egui::vec2(t, t)), 4.0, pal.border.gamma_multiply(0.5));
            return;
        };
        let img = egui::Rect::from_min_size(rect.min, egui::vec2(t, t));
        let selected = self.in_selection(idx);
        if !selected && resp.hovered() {
            ui.painter().rect_filled(rect.expand(3.0), 5.0, pal.accent.gamma_multiply(0.08));   // faint hover highlight
        }
        // large PDF cells ask for a sharp first page in the background and switch to it when ready
        let is_pdf = h.remote.to_lowercase().ends_with(".pdf") && h.remote.starts_with('/');
        // ask again at most every 2 s while the cell stays on screen; the server drops requests that stop
        let due = self.hq_asked.get(&h.remote).map_or(true, |t| t.elapsed() > Duration::from_secs(2));
        if is_pdf && t >= 180.0 && !self.hq_map.contains_key(&h.remote) && due {
            self.hq_asked.insert(h.remote.clone(), Instant::now());
            let _ = self.hq_tx.send(h.remote.clone());
        }
        let thumb_path = self.hq_map.get(&h.remote).cloned().unwrap_or_else(|| h.thumb.clone());
        match self.texture(ctx, &thumb_path) {
            Some(tex) => { egui::Image::new(&tex).paint_at(ui, fit_rect(img, tex.size_vec2())); }
            None => { ui.painter().rect_filled(img, 4.0, pal.border.gamma_multiply(0.5)); }
        }
        if selected {
            ui.painter().rect_stroke(img.expand(2.0), 4.0, Stroke::new(2.0, pal.accent), egui::StrokeKind::Outside);
        }
        let short = short_name(&h.remote);
        let (dir, base) = split_dir(&short);
        let name_font = egui::FontId::monospace(12.0);
        let small = egui::FontId::monospace(10.0);
        let txt = if selected { pal.text } else { pal.text.gamma_multiply(0.85) };
        let measure = |t: &str, f: &egui::FontId| ui.painter().layout_no_wrap(t.to_string(), f.clone(), egui::Color32::WHITE).size().x;
        let name_text = fit_text(ui, &base, &name_font, t);
        let terms = query_terms(&self.last_sent);
        // metadata fields are packed onto as few lines as fit the cell width
        let mut fields: Vec<String> = Vec::new();
        if let Some(sz) = h.size { fields.push(format!("size: {}", human_size(sz))); }
        if let Some(m) = h.mtime.as_deref() { fields.push(format!("date modified: {}", short_time(m))); }
        if let Some(n) = h.pages { fields.push(format!("pages: {n}")); }
        let mut lines: Vec<String> = vec![fit_text(ui, &format!("path: {dir}"), &small, t)];
        let mut cur = String::new();
        for f in fields {
            let joined = if cur.is_empty() { f.clone() } else { format!("{cur} · {f}") };
            if cur.is_empty() || measure(&joined, &small) <= t { cur = joined; }
            else { lines.push(std::mem::replace(&mut cur, f)); }
        }
        if !cur.is_empty() { lines.push(cur); }
        let painter = ui.painter();
        let name_galley = painter.layout_job(name_job(&name_text, &terms, &name_font, txt));
        painter.galley(egui::pos2(rect.left(), img.bottom() + 4.0), name_galley, txt);
        let mut y = img.bottom() + 18.0;
        for text in lines {
            painter.text(egui::pos2(rect.left(), y), egui::Align2::LEFT_TOP, fit_text(ui, &text, &small, t), small.clone(), pal.dim);
            y += 13.0;
        }
        if let Some(sc) = h.score {
            painter.text(egui::pos2(rect.right() - 2.0, img.top() + 2.0), egui::Align2::RIGHT_TOP,
                format!("{sc:.2}"), egui::FontId::monospace(10.0), pal.accent);
        }
        let shift = ui.input(|i| i.modifiers.shift);
        if resp.clicked() { *clicked = Some((idx, shift)); }
        if resp.double_clicked() { *dbl = true; *clicked = Some((idx, false)); }
        if resp.secondary_clicked() {
            *right = Some((idx, ui.input(|i| i.pointer.interact_pos()).unwrap_or(resp.rect.left_bottom())));
        }
    }

    fn grid_view(&mut self, ui: &mut egui::Ui, ctx: &egui::Context,
                 clicked: &mut Option<(usize, bool)>, dbl: &mut bool, right: &mut Option<(usize, egui::Pos2)>) {
        if self.group_active() { return self.grid_view_grouped(ui, ctx, clicked, dbl, right); }
        let pal = self.pal;
        let text_h = 72.0;
        // columns are as many as fit the thumbnail size, and the cells are stretched so they fill the whole width
        let gap = 10.0;
        let avail = ui.available_width();
        let cols = ((avail + gap) / (self.thumb + gap)).floor().max(1.0) as usize;
        self.grid_cols = cols;
        let t = ((avail - gap * (cols as f32 - 1.0)) / cols as f32).floor().max(16.0);
        let rows = self.total.div_ceil(cols);
        let view_h = ui.available_height() - 2.0;
        let mut area = egui::ScrollArea::vertical().max_height(view_h).auto_shrink([false, false]);
        // the spacing is set before show_rows so its row stride is exactly the one computed here
        ui.spacing_mut().item_spacing = egui::vec2(10.0, 10.0);
        let stride = t + text_h + 10.0;
        let sig = (1u8, cols, t as u32);
        if sig != self.view_sig {
            self.grid_off = (((self.anchor_v / cols) as f32 + self.anchor_dy) * stride - view_h / 2.0).max(0.0);
            area = area.vertical_scroll_offset(self.grid_off);
        }
        if self.scroll_pending {
            // keep the grid still while the selection moves inside the view; when it leaves, scroll by
            // whole rows so the rows stay aligned to the same screen positions
            let row = (self.selected / cols) as f32;
            let off = self.grid_off;
            let fits = row * stride >= off - 0.5 && (row + 1.0) * stride - 10.0 <= off + view_h + 0.5;
            if !fits {
                let visible = ((view_h + 10.0) / stride).floor().max(1.0);
                let first = (off / stride).round();
                let new_first = if row < first { row } else { row - visible + 1.0 };
                area = area.vertical_scroll_offset((new_first.max(0.0)) * stride);
            }
        }
        let out = area.show_rows(ui, t + text_h, rows, |ui, range| {
            self.ensure_rows(range.start * cols, range.end * cols);
            for row in range {
                ui.horizontal(|ui| {
                    for idx in row * cols..((row + 1) * cols).min(self.total) {
                        self.grid_cell(ui, ctx, idx, t, text_h, clicked, dbl, right);
                    }
                });
            }
        });
        self.grid_off = out.state.offset.y;
        self.view_sig = sig;
        let c = (self.grid_off + view_h / 2.0) / stride;
        self.anchor_v = c.floor() as usize * cols;
        self.anchor_dy = c.fract();
    }

    /// The group headers that enclose slot `first` but sit above it, outermost first: (slot, depth).
    /// These stay pinned at the top of the view while their group scrolls past.
    fn sticky_stack(&self, first: usize) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut cur = usize::MAX;
        for s in (0..first.min(self.gvis.len())).rev() {
            if let group::Entry::Header { depth, .. } = &self.gvis[s] {
                let d = *depth as usize;
                if d < cur { out.push((s, d)); cur = d; if d == 0 { break; } }
            }
        }
        out.reverse();
        out
    }

    /// Paints one group header across `rect` (a line above its members) and reports a click on it.
    fn group_header(&mut self, ui: &mut egui::Ui, rect: egui::Rect, slot: usize, list_cols: Option<(f32, f32, f32)>) {
        let pal = self.pal;
        let group::Entry::Header { depth, id, label, count } = self.gvis[slot].clone() else { return };
        let resp = ui.interact(rect, egui::Id::new(("ghdr", &id)), egui::Sense::click());
        // a parent-folder group is named by its folder, not the whole path
        let label = match self.group.as_ref().and_then(|g| g.specs.get(depth)) {
            Some(sp) if sp.bucket == "pf" && label.starts_with('/') =>
                label.trim_end_matches('/').rsplit('/').next().filter(|b| !b.is_empty()).unwrap_or(&label).to_string(),
            _ => label,
        };
        let folded = self.gcollapsed.contains(&id);
        let x = rect.left() + 6.0 + depth as f32 * 18.0;
        let y = rect.bottom() - 4.0;
        let painter = ui.painter();
        if resp.hovered() { painter.rect_filled(rect, 4.0, pal.accent.gamma_multiply(0.08)); }
        if self.sel_header.as_deref() == Some(id.as_str()) {
            painter.rect_filled(rect, 4.0, pal.accent.gamma_multiply(if self.list_focus { 0.30 } else { 0.08 }));
            painter.rect_filled(egui::Rect::from_min_size(rect.min, egui::vec2(3.0, rect.height())), 0.0, pal.accent);
        }
        painter.line_segment([egui::pos2(x, rect.bottom() - 1.0), egui::pos2(rect.right() - 6.0, rect.bottom() - 1.0)], Stroke::new(1.0, pal.border));
        let chev = if folded { "▸" } else { "▾" };
        let (bytes, pages) = self.gagg.get(&id).copied().unwrap_or((0, 0));
        let small = egui::FontId::monospace(11.0);
        let mut tail = format!("{}{}", group_digits(count), if folded { " (folded)" } else { "" });
        let mut limit = rect.right() - 8.0;
        let mut count_x: Option<f32> = None;
        match list_cols {
            // list: the totals sit under their own columns (size, #P); the label stops before the first of them
            Some((path_x, size_x, pages_x)) => {
                // the name stops where the NAME column does; the count sits under PATH
                limit = path_x - 8.0;
                count_x = Some(path_x);
                if bytes > 0 { painter.text(egui::pos2(size_x, y), egui::Align2::LEFT_BOTTOM, human_size(bytes), small.clone(), pal.dim); }
                if pages > 0 { painter.text(egui::pos2(pages_x, y), egui::Align2::LEFT_BOTTOM, group_digits(pages as usize), small.clone(), pal.dim); }
            }
            // grid: no columns, so the totals follow the count
            None => {
                if bytes > 0 { tail.push_str(&format!(" · {}", human_size(bytes))); }
                if pages > 0 { tail.push_str(&format!(" · {} pages", group_digits(pages as usize))); }
            }
        }
        let mono = egui::FontId::monospace(13.0);
        let tail_w = painter.layout_no_wrap(tail.clone(), small.clone(), pal.dim).size().x;
        let room = if count_x.is_some() { (limit - x).max(40.0) } else { (limit - x - tail_w - 12.0).max(40.0) };
        let full = format!("{chev} {label}");
        let mut shown = full.clone();
        if painter.layout_no_wrap(full.clone(), mono.clone(), pal.text).size().x > room {
            let chars: Vec<char> = full.chars().collect();
            let mut n = chars.len();
            while n > 1 {
                n -= 1;
                shown = format!("{}…", chars[..n].iter().collect::<String>());
                if painter.layout_no_wrap(shown.clone(), mono.clone(), pal.text).size().x <= room { break; }
            }
        }
        let galley = painter.layout_no_wrap(shown, mono, pal.text);
        painter.galley(egui::pos2(x, y - galley.size().y), galley.clone(), pal.text);
        match count_x {
            Some(cx) => { painter.text(egui::pos2(cx, y), egui::Align2::LEFT_BOTTOM, tail, small, pal.dim); }
            // too narrow for the count as well: drop it rather than overlap the totals
            None => if x + galley.size().x + 12.0 + tail_w <= limit {
                painter.text(egui::pos2(x + galley.size().x + 12.0, y), egui::Align2::LEFT_BOTTOM, tail, small, pal.dim);
            },
        }
        if resp.clicked() { self.sel_header = Some(id.clone()); self.list_focus = true; self.pending_fold = Some(id); }
    }

    /// The grid when /group is active: group headers across the full width, the members of each flowing in
    /// cells beneath. Lines have different heights, so only those inside the viewport are placed.
    fn grid_view_grouped(&mut self, ui: &mut egui::Ui, ctx: &egui::Context,
                         clicked: &mut Option<(usize, bool)>, dbl: &mut bool, right: &mut Option<(usize, egui::Pos2)>) {
        let text_h = 72.0;
        let gap = 10.0;
        let hdr_h = 34.0;
        let avail = ui.available_width();
        let cols = ((avail + gap) / (self.thumb + gap)).floor().max(1.0) as usize;
        self.grid_cols = cols;
        let t = ((avail - gap * (cols as f32 - 1.0)) / cols as f32).floor().max(16.0);
        let cell_h = t + text_h + gap;
        // lines: (slot of the header, or the first slot of up to `cols` cells, y, height)
        let mut lines: Vec<(Option<usize>, usize, usize, f32, f32)> = Vec::new();   // (header slot, first slot, n cells, y, h)
        let mut y = 0.0;
        let mut slot = 0;
        while slot < self.gvis.len() {
            if matches!(self.gvis[slot], group::Entry::Header { .. }) {
                lines.push((Some(slot), slot, 0, y, hdr_h));
                y += hdr_h;
                slot += 1;
            } else {
                let start = slot;
                while slot < self.gvis.len() && slot - start < cols && matches!(self.gvis[slot], group::Entry::Row(_)) { slot += 1; }
                lines.push((None, start, slot - start, y, cell_h));
                y += cell_h;
            }
        }
        let content_h = y;
        let view_h = ui.available_height() - 2.0;
        let mut area = egui::ScrollArea::vertical().max_height(view_h).auto_shrink([false, false]);
        let sig = (3u8, cols, t as u32);
        if sig != self.view_sig {
            if let Some(&sl) = self.gslot_of_v.get(self.anchor_v) {
                if let Some(l) = lines.iter().find(|l| l.0.is_none() && sl >= l.1 && sl < l.1 + l.2) {
                    self.grid_off = (l.3 + self.anchor_dy * l.4 - view_h / 2.0).max(0.0);
                    area = area.vertical_scroll_offset(self.grid_off);
                }
            }
        }
        if self.scroll_pending {
            {
                let sel_slot = self.sel_slot();
                let on_header = self.sel_header.is_some();
                if let Some(&(_, _, _, ly, lh)) = lines.iter().find(|l| if on_header { l.0 == Some(sel_slot) } else { l.0.is_none() && sel_slot >= l.1 && sel_slot < l.1 + l.2 }) {
                    let off = self.grid_off;
                    if ly < off || ly + lh > off + view_h {
                        // the header above the row stays in view when the row is the first of its group
                        let top = if ly < off { if on_header { ly } else { (ly - hdr_h).max(0.0) } } else { ly + lh - view_h };
                        area = area.vertical_scroll_offset(top.max(0.0));
                    }
                }
            }
        }
        let out = area.show_viewport(ui, |ui, vp| {
            ui.set_height(content_h.max(1.0));
            let origin = ui.min_rect().min;
            let first = lines.partition_point(|l| l.3 + l.4 < vp.min.y);
            let mut want: Vec<(usize, usize)> = Vec::new();
            for l in lines[first..].iter().take_while(|l| l.3 < vp.max.y) {
                if l.0.is_none() { want.push((l.1, l.1 + l.2)); }
            }
            for (a, b) in want {
                let (va, vb) = (self.gslot_v[a].unwrap_or(0), self.gslot_v[b - 1].unwrap_or(0));
                self.ensure_rows(va, vb);
            }
            let first_full = lines.partition_point(|l| l.3 < vp.min.y - 0.5);
            let stack = if self.group_active() { self.sticky_stack(lines.get(first_full).map_or(self.gvis.len(), |l| l.1)) } else { Vec::new() };
            for l in lines[first..].iter().take_while(|l| l.3 < vp.max.y) {
                let top = origin.y + l.3;
                if let Some(hs) = l.0 {
                    if l.3 < vp.min.y - 0.5 { continue; }   // pinned at the top instead
                    let rect = egui::Rect::from_min_size(egui::pos2(origin.x, top), egui::vec2(avail, hdr_h));
                    self.group_header(ui, rect, hs, None);
                    continue;
                }
                for k in 0..l.2 {
                    let Some(v) = self.gslot_v[l.1 + k] else { continue };
                    let rect = egui::Rect::from_min_size(egui::pos2(origin.x + k as f32 * (t + gap), top), egui::vec2(t, t + text_h));
                    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                        self.grid_cell(ui, ctx, v, t, text_h, clicked, dbl, right);
                    });
                }
            }
            // sticky headers: each stays at the top until the next header of its level (or higher) pushes it out
            let bg = self.pal.bg;
            for (j, &(hs, d)) in stack.iter().enumerate() {
                let next_y = lines[first_full.min(lines.len())..].iter().take_while(|l| l.3 < vp.max.y + hdr_h)
                    .find(|l| matches!(l.0, Some(s) if matches!(&self.gvis[s], group::Entry::Header { depth, .. } if *depth as usize <= d)))
                    .map(|l| l.3);
                let mut y = vp.min.y + j as f32 * hdr_h;
                if let Some(ny) = next_y { y = y.min(ny - hdr_h); }
                let rect = egui::Rect::from_min_size(egui::pos2(origin.x, origin.y + y), egui::vec2(avail, hdr_h));
                ui.painter().rect_filled(rect, 0.0, bg);
                self.group_header(ui, rect, hs, None);
            }
        });
        self.grid_off = out.state.offset.y;
        self.view_sig = sig;
        let cy = self.grid_off + view_h / 2.0;
        if let Some(l) = lines.iter().find(|l| l.0.is_none() && l.3 + l.4 > cy) {
            if let Some(v) = self.gslot_v[l.1] {
                self.anchor_v = v;
                self.anchor_dy = ((cy - l.3) / l.4).clamp(0.0, 1.0);
            }
        }
    }

    /// Ctrl+Enter: show the photo selected in Dolphin, at its real folder on the gdrive mount.
    fn reveal_selected(&mut self) {
        let Some(h) = self.hit_now(self.selected) else { return };
        let local = local_path(&h.remote).to_string_lossy().into_owned();
        std::thread::spawn(move || {
            if let Some(dir) = Path::new(&local).parent() {
                let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
            }
        });
    }

    fn copy_selection(&mut self, cut: bool) {
        let paths: Vec<PathBuf> = self.selection().into_iter()
            .filter_map(|i| self.hit_now(i)).map(|h| local_path(&h.remote))
            .filter(|p| p.exists()).collect();
        if paths.is_empty() {
            self.status = "nothing local to copy".into();
            return;
        }
        clipboard_files(&paths, cut);
        self.status = format!("{} {} file(s) on the clipboard", if cut { "cut" } else { "copied" }, paths.len());
    }

    fn accept_candidate(&mut self) {
        if let Some((rep, _)) = self.cands.get(self.cand_sel).cloned() {
            let (start, _) = completions_multi(&self.query, &self.facets, &self.history, self.cand_multi);
            self.query = apply(&self.query, start, &rep);
            self.last_change = Instant::now() - Duration::from_millis(200);
            self.cursor_end = true;
        }
        self.popup = false;
        self.cand_multi = None;
    }

    fn texture(&mut self, ctx: &egui::Context, path: &str) -> Option<TextureHandle> {
        if let Some(t) = self.textures.get(path) { return Some(t.clone()); }
        if self.missing.contains(path) || !Path::new(path).exists() { return None; }
        let img = image::open(path).ok()?.to_rgba8();
        let (w, h) = img.dimensions();
        let ci = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], img.as_raw());
        let tex = ctx.load_texture(path, ci, egui::TextureOptions::LINEAR);
        self.textures.insert(path.to_string(), tex.clone());
        Some(tex)
    }
}

/// Folder and base name; an entry directly under the root (e.g. "/etc") keeps "/" as its folder.
fn split_dir(p: &str) -> (String, String) {
    match p.rsplit_once('/') {
        Some(("", b)) => ("/".to_string(), b.to_string()),
        Some((d, b)) => (d.to_string(), b.to_string()),
        None => (String::new(), p.to_string()),
    }
}

/// Display-only prefix rewrite from the git-excluded ~/.config/indexes/win-display.txt, one `server-prefix=>Windows prefix`
/// per line (e.g. a mounted share shown as its drive letter). A matching directory is shown with backslashes.
fn win_display(dir: &str) -> String {
    static MAP: std::sync::OnceLock<Vec<(String, String)>> = std::sync::OnceLock::new();
    let map = MAP.get_or_init(|| {
        let p = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/indexes/win-display.txt"));
        let txt = p.and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        txt.lines().filter_map(|l| l.split_once("=>")).map(|(a, b)| (a.trim().to_string(), b.trim().to_string())).filter(|(a, _)| !a.is_empty()).collect()
    });
    for (pre, win) in map {
        let p = pre.trim_end_matches('/');
        if dir == p || dir.starts_with(&format!("{p}/")) {
            return format!("{}{}", win, dir[p.len()..].trim_start_matches('/').replace('/', "\\"));
        }
    }
    dir.to_string()
}

fn short_name(remote: &str) -> String {
    // "gdrive-crypt:photos/<folder>/<file>.jpg" -> "photos/<folder>/<file>.jpg"
    remote.split_once(':').map(|(_, p)| p.trim_start_matches('/')).unwrap_or(remote).to_string()
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // dev hook: IMAGES_TIMING=1 prints how many rows the first frame has and how long after start it is, then quits
        if std::env::var_os("IMAGES_TIMING").is_some() {
            self.drain();
            eprintln!("first frame: {} results, {} rows loaded, {} ms after start", self.total, self.pages.values().map(|p| p.len()).sum::<usize>(), STARTED.get().map_or(0, |t| t.elapsed().as_millis()));
            std::process::exit(0);
        }
        // dev hook: IMAGES_SHOT=<png> saves the window once the results have settled, then quits
        if let Ok(path) = std::env::var("IMAGES_SHOT") {
            self.shot_frames += 1;
            if self.shot_frames == 90 { ui.ctx().send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default())); }
            let shot = ui.input(|i| i.events.iter().find_map(|e| if let egui::Event::Screenshot { image, .. } = e { Some(image.clone()) } else { None }));
            if let Some(img) = shot {
                let (w, h) = (img.width() as u32, img.height() as u32);
                let raw: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
                if let Some(buf) = image::RgbaImage::from_raw(w, h, raw) { let _ = buf.save(&path); }
                std::process::exit(0);
            }
            ui.ctx().request_repaint();
        }
        let keys = self.keys.clone();
        let ctx = ui.ctx().clone();
        let pal = self.pal;
        ui.painter().rect_filled(ui.max_rect(), 0.0, pal.bg);
        // Ctrl+wheel and trackpad pinch: zoom the thumbnails, not the whole UI
        let zd = ui.input(|i| i.zoom_delta());
        if (zd - 1.0).abs() > 1e-4 {
            self.thumb = (self.thumb * zd).clamp(16.0, 800.0);
        }
        // Ctrl+- / Ctrl++ (Ctrl+= too): the same zoom as Ctrl+wheel, one step per press, repeating while held
        let mut preset: Option<f32> = None;
        let steps = ui.input_mut(|i| {
            let mut n = 0i32;
            i.events.retain(|e| {
                if let egui::Event::Key { key, pressed: true, modifiers, .. } = e {
                    if modifiers.ctrl && !modifiers.alt {
                        match key {
                            Key::Plus | Key::Equals => { n += 1; return false; }
                            Key::Minus => { n -= 1; return false; }
                            Key::Num0 => { preset = Some(16.0); return false; }  // most zoomed out: the column list
                            Key::Num9 => { preset = Some(320.0); return false; } // large thumbnails, short of the maximum
                            _ => {}
                        }
                    }
                }
                true
            });
            n
        });
        if let Some(p) = preset {
            self.thumb = p;
            self.scroll_pending = true;
        } else if steps != 0 {
            self.thumb = (self.thumb * 1.15f32.powi(steps)).clamp(16.0, 800.0);
        }
        ctx.set_zoom_factor(1.0);
        // wheel steps cover more when zoomed in (bigger rows); scaled on the scroll delta only,
        // because egui also derives the zoom step from the wheel delta
        let row_h = (self.thumb + 4.0).max(20.0);
        ctx.options_mut(|o| o.input_options.line_scroll_speed = 100.0);
        // ctrl+wheel zoom: half the default step, so zooming is gentler
        ctx.options_mut(|o| o.input_options.scroll_zoom_speed = 1.0 / 400.0);
        let scroll_boost = (row_h / 60.0).clamp(1.0, 6.0);
        ui.input_mut(|i| i.smooth_scroll_delta *= scroll_boost);
        let grid = self.thumb >= GRID_ZOOM;
        // the score column only exists for photo results
        let show_score = self.pages.values().flatten().any(|h| h.score.is_some());
        let nx = self.extra_cols.len();
        let extra_cols = self.extra_cols.clone();

        if self.close_now {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        self.drain();

        // debounced live search: fire once typing pauses
        if self.query != self.last_sent {
            // a content search (/fts, /chroma) is heavy: wait for a real pause in typing before asking
            let pause = if is_fts(&self.query) { 300 } else { 25 };
            if self.last_change.elapsed() >= Duration::from_millis(pause) {
                self.send_query();
            } else {
                ctx.request_repaint_after(Duration::from_millis(if is_fts(&self.query) { 300 } else { 25 }));      // come back right after the pause
            }
        }
        // follow the wallpaper: re-read the colour scheme when the recolour script rewrote it
        if self.scheme_check.elapsed() >= Duration::from_secs(1) {
            self.scheme_check = Instant::now();
            let m = std::fs::metadata(&cfg().scheme).and_then(|m| m.modified()).ok();
            if m != self.scheme_mtime {
                self.scheme_mtime = m;
                self.pal = load_palette(&cfg().scheme);
            }
        }
        // live refresh: when the catalog changed and you have been idle for a moment, run the same query again
        // (never while typing, with a menu or properties open, or mid-navigation, so the list does not move under you)
        if ctx.input(|i| !i.events.is_empty() || i.pointer.delta() != egui::Vec2::ZERO) {
            self.last_input = Instant::now();
        }
        let ver = self.ver.load(Ordering::Relaxed);
        if self.ver_applied == 0 {
            self.ver_applied = ver;
        } else if ver != self.ver_applied && self.query == self.last_sent && !self.busy
            && self.last_input.elapsed() >= Duration::from_millis(1500)
            && !self.refreshing && self.last_refresh.elapsed() >= Duration::from_secs(3)
            && self.props.is_none() && self.menu_at.is_none() {
            self.ver_applied = ver;
            self.refresh_in_place();
        }
        if self.first_frame {
            self.first_frame = false;
            ui.memory_mut(|m| m.request_focus(egui::Id::new("query")));
        }
        // Alt+D: back to the search box from anywhere (results list, snippets)
        if ui.input_mut(|i| i.consume_key(egui::Modifiers::ALT, Key::D)) {
            self.list_focus = false;
            self.snip_focus = false;
            ui.memory_mut(|m| m.request_focus(egui::Id::new("query")));
        }

        // tabs: Ctrl+T new, Ctrl+Tab / Ctrl+Shift+Tab next / previous, Ctrl+W close
        {
            let (t_new, t_next, t_prev, t_close) = ui.input_mut(|i| (
                i.consume_key(egui::Modifiers::CTRL, Key::T),
                i.consume_key(egui::Modifiers::CTRL, Key::Tab),
                i.consume_key(egui::Modifiers::CTRL | egui::Modifiers::SHIFT, Key::Tab),
                i.consume_key(egui::Modifiers::CTRL, Key::W),
            ));
            if t_new || t_next || t_prev || t_close {
                ui.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Text(_))));
            }
            let n = self.tabs.len();
            if t_new && self.trash_pending.is_none() { self.tab_new(&ctx); }
            else if t_next && n > 1 { let to = (self.tab_cur + 1) % n; self.tab_switch(&ctx, to); }
            else if t_prev && n > 1 { let to = (self.tab_cur + n - 1) % n; self.tab_switch(&ctx, to); }
            else if t_close && n > 1 { let i = self.tab_cur; self.tab_close(&ctx, i); }
        }
        // holding Ctrl+J/K (or any Ctrl chord) repeats as key events plus stray text events: drop the text
        // so a held chord never types into the query box
        // Auto-repeat of a held Ctrl+J/K/H/L can arrive without the Ctrl modifier (and with the letter as
        // text), so remember the chord from its first press and treat repeats of that key as the chord
        let mut chord = self.chord_key;
        ui.input_mut(|i| {
            let ctrl_now = i.modifiers.ctrl || (i.modifiers.command && !i.modifiers.alt);
            for e in i.events.iter_mut() {
                if let egui::Event::Key { key, pressed, modifiers, .. } = e {
                    if !matches!(key, Key::J | Key::K | Key::H | Key::L) { continue; }
                    if !*pressed {
                        if chord == Some(*key) { chord = None; }
                    } else if modifiers.ctrl {
                        chord = Some(*key);
                    } else if chord == Some(*key) {
                        modifiers.ctrl = true;
                        modifiers.command = true;
                    }
                }
            }
            if ctrl_now || chord.is_some() {
                i.events.retain(|e| match e {
                    egui::Event::Text(t) => !(ctrl_now || (chord.is_some() && matches!(t.as_str(), "j" | "k" | "h" | "l" | "J" | "K" | "H" | "L"))),
                    _ => true,
                });
            }
        });
        self.chord_key = chord;

        // Delete: only when the confirmation dialog is closed
        let del = self.trash_pending.is_none() && ui.input(|i| i.key_pressed(Key::Delete));
        let del_perm = ui.input(|i| i.modifiers.shift);   // Shift+Delete: erase for good instead of trashing
        if del && self.list_focus && !self.snip_focus && !self.popup && self.total > 0 && self.sel_header.is_none() {
            self.request_trash(del_perm);
        }

        // Shift+arrows extend the list selection; consume them before the query box sees them
        // (every queued press counts, so holding the key keeps extending; left/right only in the grid,
        // in the list they stay with the query box's own shift-selection)
        let shift_down_n = take_count(ui, egui::Modifiers::SHIFT, Key::ArrowDown);
        let shift_up_n = take_count(ui, egui::Modifiers::SHIFT, Key::ArrowUp);
        let (shift_left_n, shift_right_n) = if grid && self.list_focus {
            (take_count(ui, egui::Modifiers::SHIFT, Key::ArrowLeft), take_count(ui, egui::Modifiers::SHIFT, Key::ArrowRight))
        } else { (0, 0) };

        // rebinding a shortcut in the settings window: the next key press (with its modifiers) becomes the binding
        if let Some((act, idx)) = self.rebind {
            let ev = ui.input(|i| i.events.iter().find_map(|e| match e {
                egui::Event::Key { key, pressed: true, modifiers, .. } => Some((*key, *modifiers)),
                _ => None,
            }));
            if let Some((key, m)) = ev {
                let bare = !m.ctrl && !m.alt && !m.shift;
                let f_key = { let n = key.name(); n.starts_with('F') && n[1..].parse::<u8>().is_ok() };
                if key == Key::Escape && bare {
                    self.rebind_msg.clear();
                } else if key == Key::Backspace && bare {
                    if let Some(list) = self.keys.map.get_mut(act) { if idx < list.len() { list.remove(idx); } }
                    self.rebind_msg.clear();
                    self.settings.save(&self.keys);
                } else if bare && !f_key {
                    self.rebind_msg = "Use Ctrl, Alt or Shift with the key (a bare letter would type into the query), or an F key.".into();
                } else {
                    let chord = Chord { ctrl: m.ctrl, alt: m.alt, shift: m.shift, key };
                    if let Some(other) = self.keys.conflict(chord, act) {
                        self.rebind_msg = format!("{} is already used for: {}", chord.label(), other);
                    } else {
                        let list = self.keys.map.entry(act.to_string()).or_default();
                        if idx < list.len() { list[idx] = chord; } else { list.push(chord); }
                        self.rebind_msg.clear();
                        self.settings.save(&self.keys);
                    }
                }
                self.rebind = None;
            }
            // while rebinding nothing else may react to the keys
            ui.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Key { .. } | egui::Event::Text(_) | egui::Event::Copy | egui::Event::Cut | egui::Event::Paste(_))));
        }
        // settings: Ctrl+P by default (the same key as Everything's Tools > Options)
        if keys.consume(ui, "settings") {
            self.settings_open = !self.settings_open;
        }
        if keys.consume(ui, "new_window") && !self.popup { self.spawn_window(); }
        self.sync_shared();
        // completion keys: consumed before the text edit sees them (so Tab does not move focus)
        let tab = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Tab));
        // Tab in the results list hands focus back to the query box (and does not complete anything);
        // Tab in the query box stays completion only
        let hdr_sel = if self.list_focus && !self.popup && self.group_active() { self.sel_header.clone() } else { None };
        // Space on a selected section header folds / unfolds it, like Tab
        if hdr_sel.is_some() && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Space)) {
            ui.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Text(t) if t == " ")));
            if let Some(id) = &hdr_sel { self.toggle_group(id); }
        }
        let tab = if tab && self.list_focus && !self.popup {
            if let Some(id) = &hdr_sel { self.toggle_group(id); }
            else {
                self.list_focus = false;
                ui.memory_mut(|m| m.request_focus(egui::Id::new("query")));
            }
            false
        } else {
            tab
        };
        // with the history popup open Tab belongs to it (below), not to completion
        let hist_tab = tab && self.hist_popup;
        let tab = tab && !self.hist_popup;
        // emacs-style Ctrl+E: caret to the end of the query (Ctrl+A keeps selecting everything)
        if keys.consume(ui, "caret_end") {
            self.cursor_end = true;
        }
        let ctrl_space = keys.consume(ui, "complete");
        if (tab || ctrl_space) && !self.popup && self.path_pane.is_none() && path_fragment(&self.query).is_some() {
            let (start, frag) = path_fragment(&self.query).unwrap_or((0, String::new()));
            let (tx, rx) = channel();
            let mut p = PathPane { start, frag, total: 0, pages: HashMap::new(), pending: HashSet::new(), sel: 0, tx, rx };
            request_path_page(&mut p, 0);
            self.path_pane = Some(p);
        } else if (tab || ctrl_space) && !self.popup && self.face_pane.is_none() && self.query.trim_end().ends_with("/face") {
            let q = self.query.trim_end().to_string();
            let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            let (tx, rx) = channel();
            std::thread::spawn(move || { let _ = tx.send(fetch_faces(seed)); });
            self.face_pane = Some(FacePane { items: Vec::new(), sel: 0, cols: 6, scroll_pending: false, prefix: q[..q.len() - "/face".len()].to_string(), loading: true, rx });
        } else if (tab || ctrl_space) && !self.popup {
            let (start, cands) = completions(&self.query, &self.facets, &self.history);
            match cands.len() {
                // nothing to complete: Tab hands focus to the results (query-dsl.md "Focus between search box and results")
                0 => { if tab && self.total > 0 { self.list_focus = true; } }
                1 => {
                    self.query = apply(&self.query, start, &cands[0].0);
                    self.last_change = Instant::now();
                    self.cursor_end = true;
                }
                _ => {
                    self.cands = cands;
                    self.cand_sel = 0;
                    self.popup = true;
                }
            }
        } else if tab && self.popup {
            self.accept_candidate();
        } else if ctrl_space && self.popup {
            // AND-narrow: a literal space keeps the popup open and the next word must match too
            if self.cand_multi.is_none() {
                let (start, _) = completions(&self.query, &self.facets, &self.history);
                self.cand_multi = Some(start);
            }
            if !self.query.ends_with(' ') { self.query.push(' '); }
            self.cursor_end = true;
        }
        if let Some(p) = self.face_pane.as_mut() {
            if let Ok(items) = p.rx.try_recv() { p.items = items; p.loading = false; }
        }
        match (path_fragment(&self.query), self.path_pane.as_mut()) {
            (None, Some(_)) => self.path_pane = None,
            (Some((start, frag)), Some(p)) => {
                if frag != p.frag || start != p.start {
                    p.start = start;
                    p.frag = frag;
                    p.total = 0;
                    p.pages.clear();
                    p.pending.clear();
                    p.sel = 0;
                    request_path_page(p, 0);
                }
                while let Ok(pg) = p.rx.try_recv() {
                    if pg.frag == p.frag {
                        p.total = pg.total;
                        p.pending.remove(&pg.page);
                        p.pages.insert(pg.page, pg.items);
                    }
                }
            }
            _ => {}
        }
        if let Some(p) = self.path_pane.as_mut() {
            let (down, up, enter, esc) = ui.input_mut(|i| (
                i.consume_key(egui::Modifiers::NONE, Key::ArrowDown) | keys.consume_in(i, "next"),
                i.consume_key(egui::Modifiers::NONE, Key::ArrowUp) | keys.consume_in(i, "prev"),
                i.consume_key(egui::Modifiers::NONE, Key::Enter) | i.consume_key(egui::Modifiers::NONE, Key::Tab),
                i.consume_key(egui::Modifiers::NONE, Key::Escape),
            ));
            if p.total > 0 {
                if down { p.sel = (p.sel + 1).min(p.total - 1); }
                if up { p.sel = p.sel.saturating_sub(1); }
            }
            if esc {
                self.path_pane = None;
            } else if enter {
                let chosen = p.pages.get(&(p.sel / PATH_PAGE)).and_then(|v| v.get(p.sel % PATH_PAGE)).cloned();
                if let Some(value) = chosen {
                    let shown = if value.contains(' ') { format!("\"{value}\"") } else { value };
                    self.query = format!("{}{} ", &self.query[..p.start], shown);
                    self.last_change = Instant::now() - Duration::from_millis(400);
                    self.cursor_end = true;
                    self.path_pane = None;
                }
            }
        }
        if self.face_pane.is_some() {
            let (l, r, u, d, enter, esc) = ui.input_mut(|i| (
                i.consume_key(egui::Modifiers::NONE, Key::ArrowLeft) | keys.consume_in(i, "item_prev"),
                i.consume_key(egui::Modifiers::NONE, Key::ArrowRight) | keys.consume_in(i, "item_next"),
                i.consume_key(egui::Modifiers::NONE, Key::ArrowUp) | keys.consume_in(i, "prev"),
                i.consume_key(egui::Modifiers::NONE, Key::ArrowDown) | keys.consume_in(i, "next"),
                i.consume_key(egui::Modifiers::NONE, Key::Enter),
                i.consume_key(egui::Modifiers::NONE, Key::Escape),
            ));
            if let Some(p) = self.face_pane.as_mut() {
                let n = p.items.len();
                let cols = p.cols.max(1);
                if n > 0 {
                    let before = p.sel;
                    if r { p.sel = (p.sel + 1).min(n - 1); }
                    if l { p.sel = p.sel.saturating_sub(1); }
                    if d { p.sel = (p.sel + cols).min(n - 1); }
                    if u { p.sel = p.sel.saturating_sub(cols); }
                    if p.sel != before { p.scroll_pending = true; }
                }
            }
            if esc { self.face_pane = None; }
            else if enter {
                if let Some(p) = self.face_pane.take() {
                    if let Some((id, _)) = p.items.get(p.sel) {
                        self.query = format!("{}/face \"@{}\" ", p.prefix, id);
                        self.last_change = Instant::now() - Duration::from_millis(400);
                        self.cursor_end = true;
                    }
                }
            }
        }
        if self.popup {
            // popup keys: Up/Down or Ctrl+J/K move, Enter accepts, Esc closes only the popup
            let (down, up, enter, esc, cj, ck) = ui.input_mut(|i| {
                (
                    i.key_pressed(Key::ArrowDown),
                    i.key_pressed(Key::ArrowUp),
                    i.key_pressed(Key::Enter) && !i.modifiers.ctrl,
                    i.key_pressed(Key::Escape),
                    false,
                    false,
                )
            });
            let (cj_n, ck_n) = (take_act(ui, &keys, "next"), take_act(ui, &keys, "prev"));
            // Space accepts like Tab and Enter (its text event is dropped so no space is typed); Ctrl+Space is left alone
            let space = ui.input_mut(|i| {
                if i.modifiers.ctrl || i.modifiers.alt || i.modifiers.command { return false; }
                let sp = i.consume_key(egui::Modifiers::NONE, Key::Space);
                if sp { i.events.retain(|e| !matches!(e, egui::Event::Text(t) if t == " ")); }
                sp
            });
            let n = self.cands.len();
            if esc { self.popup = false; self.cand_multi = None; }
            else if enter || space { self.accept_candidate(); }
            else if n > 0 {
                let _ = (cj, ck);
                if down { self.cand_sel = (self.cand_sel + 1) % n; }
                if up { self.cand_sel = (self.cand_sel + n - 1) % n; }
                self.cand_sel = (self.cand_sel + cj_n % n + n - ck_n % n) % n;
            }
        }
        // typing while the popup is open narrows it in place
        if self.popup && self.query != self.popup_q {
            let (_, cands) = completions_multi(&self.query, &self.facets, &self.history, self.cand_multi);
            if cands.is_empty() { self.popup = false; self.cand_multi = None; } else { self.cands = cands; self.cand_sel = 0; }
        }
        self.popup_q = self.query.clone();

        // keys (only the ones the list owns; typing goes to the query box)
        let n = self.total;
        // Ctrl+R / F4: search history popup, seeded from the current text
        let hist_key = keys.consume(ui, "history");
        if hist_key && !self.hist_popup && !self.popup && self.trash_pending.is_none() && self.props.is_none() {
            self.hist_popup = true;
            self.hist_sel = 0;
            self.hist_picked = false;
        }
        if self.hist_popup {
            let picked = self.hist_picked;
            // Tab / Space accept a highlighted entry like Enter (Space's text event is dropped too)
            let space = ui.input_mut(|i| {
                if !picked { return false; }
                let sp = i.consume_key(egui::Modifiers::NONE, Key::Space);
                if sp { i.events.retain(|e| !matches!(e, egui::Event::Text(t) if t == " ")); }
                sp
            });
            // like the completion menu, Tab confirms the highlighted entry (the first one if none is yet)
            if hist_tab { self.hist_picked = true; }
            let (down, up, enter, esc) = ui.input_mut(|i| (
                i.consume_key(egui::Modifiers::NONE, Key::ArrowDown) | keys.consume_in(i, "next"),
                i.consume_key(egui::Modifiers::NONE, Key::ArrowUp) | keys.consume_in(i, "prev"),
                i.consume_key(egui::Modifiers::NONE, Key::Enter),
                i.consume_key(egui::Modifiers::NONE, Key::Escape),
            ));
            let matches = self.hist_matches();
            let m = matches.len();
            if esc { self.hist_popup = false; }
            else if enter || hist_tab || space {
                if let Some(q) = matches.get(self.hist_sel).filter(|_| self.hist_picked).cloned() {
                    self.query = q;
                    self.last_change = Instant::now() - Duration::from_millis(200);
                    self.cursor_end = true;
                }
                self.hist_popup = false;
            } else if m > 0 {
                if down {
                    if self.hist_picked { self.hist_sel = (self.hist_sel + 1).min(m - 1); }
                    else { self.hist_picked = true; self.hist_sel = 0; }
                }
                if up && self.hist_picked { self.hist_sel = self.hist_sel.saturating_sub(1); }
            }
            self.hist_sel = self.hist_sel.min(m.saturating_sub(1));
        }

        // Ctrl+J / Ctrl+K from the query box: focus the list at the first / last entry
        // Ctrl+J/K/H/L: count every queued press (holding the key auto-repeats), so holding moves smoothly
        // while the completion popup is open, Ctrl+J/K belong to it (read further below), not the list
        let ctrl_j_n = if self.popup { 0 } else { take_act(ui, &keys, "next") };
        let ctrl_k_n = if self.popup { 0 } else { take_act(ui, &keys, "prev") };
        let ctrl_j = ctrl_j_n > 0;
        let ctrl_k = ctrl_k_n > 0;
        let was_list = self.list_focus;
        // query-dsl.md "Search-box history": from the query box Ctrl+K is Up (history back) and Ctrl+J is Down
        // (history forward, but only once a history walk is in progress; otherwise it enters the results)
        let box_free = !was_list && !self.popup && !self.hist_popup && self.trash_pending.is_none() && self.props.is_none();
        let kb_up = box_free && ctrl_k;
        let kb_down = box_free && ctrl_j && self.hist_pos.is_some();
        if !was_list && (n > 0 || (self.group_active() && !self.gvis.is_empty())) && !self.popup && self.trash_pending.is_none() && self.props.is_none() && (ctrl_j || ctrl_k) && !kb_up && !kb_down {
            self.list_focus = true;
            if self.group_active() && !self.gvis.is_empty() { let t = if ctrl_j { 0 } else { self.gvis.len() - 1 }; self.select_slot(t); }
            else { self.move_cursor(if ctrl_j { 0 } else { n - 1 }, false); }
        }
        let (down, up, left, right, pgdn, pgup, home, end, enter, ctrl_enter, esc, _cj, _ck) = ui.input(|i| {
            (
                i.key_pressed(Key::ArrowDown),
                i.key_pressed(Key::ArrowUp),
                // FOCUS GUARD: Left/Right/Home/End (with any modifiers) are the query box's caret keys. They
                // reach the results ONLY while the results list itself has focus (`was_list`); there is no
                // other path. New result-navigation keys that the text field also uses must go through
                // `list_only` too.
                list_only(was_list, i.key_pressed(Key::ArrowLeft)),
                list_only(was_list, i.key_pressed(Key::ArrowRight)),
                i.key_pressed(Key::PageDown),
                i.key_pressed(Key::PageUp),
                list_only(was_list, i.key_pressed(Key::Home)),
                list_only(was_list, i.key_pressed(Key::End)),
                i.key_pressed(Key::Enter) && !i.modifiers.ctrl && !i.modifiers.alt,
                keys.pressed_in(i, "reveal"),
                i.key_pressed(Key::Escape),
                false,
                false,
            )
        });
        // Up / Down in the query box walk the search history like a shell (same list as Ctrl+R / F4);
        // typing anything resets it. Down with no history walk in progress still moves through the results.
        let (mut down, mut up) = (down, up);
        let plain = !ui.input(|i| i.modifiers.ctrl || i.modifiers.shift || i.modifiers.alt);
        if !self.list_focus && !self.popup && !self.hist_popup && self.trash_pending.is_none() && self.props.is_none()
            && (plain || kb_up || kb_down)
        {
            up = (up && plain) || kb_up;
            down = (down && plain) || kb_down;
            if self.hist_pos.is_some() && self.query != self.hist_applied { self.hist_pos = None; }
            let len = self.history.len();
            let mut set: Option<String> = None;
            if up && len > 0 {
                let next = self.hist_pos.map_or(0, |p| p + 1);
                if next < len {
                    if self.hist_pos.is_none() { self.hist_draft = self.query.clone(); }
                    self.hist_pos = Some(next);
                    set = Some(self.history[len - 1 - next].clone());
                }
                up = false;
            } else if down && self.hist_pos.is_some() {
                let p = self.hist_pos.unwrap();
                if p == 0 { self.hist_pos = None; set = Some(self.hist_draft.clone()); }
                else { self.hist_pos = Some(p - 1); set = Some(self.history[len - p].clone()); }
                down = false;
            }
            if kb_up { up = false; }
            if kb_down { down = false; }
            if let Some(q) = set {
                self.hist_applied = q.clone();
                self.query = q;
                self.last_change = Instant::now() - Duration::from_millis(200);
                self.cursor_end = true;
            }
        }
        // Esc closes the innermost thing first: menu, then properties, then the window
        if esc && !self.popup && self.trash_pending.is_none() {   // the delete dialog takes Esc itself
            if self.menu_at.is_some() { self.menu_at = None; self.menu_hit = None; }
            else if self.settings_open { self.settings_open = false; self.idx_loaded = false; }
            else if self.props.is_some() { self.props = None; }
            else { ctx.send_viewport_cmd(egui::ViewportCommand::Close); }
        }
        // grouped views: the cursor also visits the section headers (see nav_step / nav_left / nav_right)
        let (mut ctrl_j_n, mut ctrl_k_n) = (ctrl_j_n, ctrl_k_n);
        let (mut left, mut right, mut enter) = (left, right, enter);
        let (mut carry_h, mut carry_l) = (0usize, 0usize);   // Ctrl+H / Ctrl+L presses the plain row movement below still gets
        let gnav = self.group_active() && !self.gvis.is_empty() && !self.popup && !self.hist_popup && self.trash_pending.is_none() && self.props.is_none();
        if gnav {
            let cols = if grid { self.grid_cols.max(1) } else { 1 };
            let (shift, ctrl, alt) = ui.input(|i| (i.modifiers.shift, i.modifiers.ctrl, i.modifiers.alt));
            if !was_list && down && !shift && !ctrl && !alt {
                // Down from the query box enters the list on its first entry (the first header)
                self.list_focus = true;
                self.select_slot(0);
                down = false;
            } else if was_list && !shift {
                let (dn, upn) = ((down as usize) + ctrl_j_n, (up as usize) + ctrl_k_n);
                for _ in 0..dn { self.nav_step(true, cols, grid); }
                for _ in 0..upn {
                    if self.sel_slot() == 0 {
                        self.list_focus = false;     // Up from the very first entry hands focus back to the query box
                        break;
                    }
                    self.nav_step(false, cols, grid);
                }
                if dn + upn > 0 { down = false; up = false; ctrl_j_n = 0; ctrl_k_n = 0; }
            }
            if was_list && self.list_focus {
                let (h_n0, l_n0) = (take_act(ui, &keys, "item_prev"), take_act(ui, &keys, "item_next"));
                let plain_mod = !shift && !ctrl && !alt;
                if left && plain_mod && (self.sel_header.is_some() || !grid || self.at_run_col0(cols)) {
                    self.nav_left();
                    left = false;
                }
                if right && plain_mod && self.sel_header.is_some() {
                    self.nav_right();
                    right = false;
                }
                for _ in 0..h_n0 {
                    if self.sel_header.is_some() || !grid || self.at_run_col0(cols) { self.nav_left(); } else { carry_h += 1; }
                }
                for _ in 0..l_n0 {
                    if self.sel_header.is_some() { self.nav_right(); } else { carry_l += 1; }
                }
                if enter && self.sel_header.is_some() {
                    if let Some(id) = self.sel_header.clone() { self.toggle_group(&id); }
                    enter = false;
                }
            }
        }
        let alt_enter = ui.input(|i| keys.pressed_in(i, "properties") && self.sel_header.is_none());
        if alt_enter && n > 0 && !self.popup && self.trash_pending.is_none() { self.open_props(self.selected); }
        let f10 = keys.consume(ui, "menu");
        if f10 && n > 0 && !self.popup && self.trash_pending.is_none() && self.sel_header.is_none() {
            let at = self.row_rects.get(&self.selected).map(|r| r.left_bottom()).unwrap_or(egui::pos2(40.0, 120.0));
            self.open_menu(at, self.selected);
        }
        let qsel = query_has_selection(&ctx);
        if !qsel && !self.snip_focus && !self.popup && self.trash_pending.is_none() && self.props.is_none() && n > 0 {
            let key_c = keys.consume(ui, "copy");
            let key_x = keys.consume(ui, "cut");
            // egui-winit may report Ctrl+C / Ctrl+X as copy/cut events instead of key presses
            let ev_copy = ui.input_mut(|i| { let had = i.events.iter().any(|e| matches!(e, egui::Event::Copy)); i.events.retain(|e| !matches!(e, egui::Event::Copy)); had });
            let ev_cut = ui.input_mut(|i| { let had = i.events.iter().any(|e| matches!(e, egui::Event::Cut)); i.events.retain(|e| !matches!(e, egui::Event::Cut)); had });
            if (key_c || ev_copy) && self.sel_header.is_none() { self.copy_selection(false); }
            if (key_x || ev_cut) && self.list_focus && self.sel_header.is_none() { self.copy_selection(true); }
            if take_act(ui, &keys, "fold") > 0 && self.group_active() {
                if let Some(id) = self.sel_header.clone().or_else(|| self.group_of(self.selected)) { self.toggle_group(&id); }
            }
        }
        if n > 0 && !self.popup {
            let cols = if grid { self.grid_cols.max(1) } else { 1 };
            let shift_any = ui.input(|i| i.modifiers.shift);
            // Ctrl+H / Ctrl+L: previous / next item, in grid and list alike (consumed before the query box)
            let h_n = take_act(ui, &keys, "item_prev") + carry_h;
            let l_n = take_act(ui, &keys, "item_next") + carry_l;
            let j_n = if was_list { ctrl_j_n } else { 0 };
            let k_n = if was_list { ctrl_k_n } else { 0 };
            let cur = self.selected as i64;
            // all movement in this frame is summed, then applied once (clamped to the list)
            let mut delta: i64 = 0;
            let mut abs: Option<usize> = None;
            let mut extend = shift_any;
            let mut any = false;
            if grid && right { delta += 1; any = true; }
            if grid && left { delta -= 1; any = true; }
            delta += l_n as i64; delta -= h_n as i64;
            if h_n + l_n > 0 { any = true; }
            let down_steps = (down as i64) + j_n as i64;
            let up_steps = (up as i64) + k_n as i64;
            if down_steps + up_steps > 0 { any = true; }
            let vertical = |this: &App, from: i64, steps: i64| -> i64 {
                if grid && this.group_active() { this.vstep(from.max(0) as usize, steps, cols) as i64 - from } else { cols as i64 * steps }
            };
            delta += vertical(self, cur, down_steps - up_steps);
            if shift_down_n + shift_up_n + shift_left_n + shift_right_n > 0 {
                delta += vertical(self, cur, shift_down_n as i64 - shift_up_n as i64) + shift_right_n as i64 - shift_left_n as i64;
                extend = true;
                any = true;
            }
            let row_h = if grid { self.thumb + 68.0 } else { (self.thumb + 4.0).max(20.0) };
            let rows = ((self.results_h / row_h).floor() as i64).max(1);
            let per_page = if grid { rows * cols as i64 } else { rows };
            let page = if ui.input(|i| i.modifiers.ctrl) { per_page * 2 } else { per_page };
            if pgdn { delta += page; any = true; }
            if pgup { delta -= page; any = true; }
            if home { abs = Some(0); any = true; }
            if end { abs = Some(n - 1); any = true; }
            if any {
                // browsing results after typing counts as use, once typing has paused
                if self.last_change.elapsed() >= Duration::from_millis(400) { self.record_history(); }
                let target = abs.unwrap_or_else(|| (cur + delta).clamp(0, n as i64 - 1) as usize);
                self.move_cursor(target, extend);
                // Down into the results puts the keyboard focus on the list (so Up moves back up, instead of walking the query
                // history); Up from the first row hands it back to the query box, where the next Up opens the history
                if down_steps > 0 && !was_list { self.list_focus = true; }
                else if was_list && cur == 0 && up_steps > 0 && delta < 0 && down_steps == 0 { self.list_focus = false; }
            }
        }
        if enter && n > 0 && !self.popup && !self.hist_popup && self.trash_pending.is_none() {
            if self.last_change.elapsed() >= Duration::from_millis(400) { self.record_history(); }
            self.open_selected();
        }
        if ctrl_enter && n > 0 && !self.popup && self.sel_header.is_none() { self.reveal_selected(); }

        // confirmation dialog: plain Yes / No. Y or Enter = yes (Enter not for permanent delete), N or Esc = no
        if let Some(files) = self.trash_pending.clone() {
            let total: u64 = files.iter().map(|(_, s)| *s).sum();
            let perm = self.trash_perm;
            let (esc, n_key, y_key, enter) = ui.input_mut(|i| (
                i.consume_key(egui::Modifiers::NONE, Key::Escape),
                i.consume_key(egui::Modifiers::NONE, Key::N),
                i.consume_key(egui::Modifiers::NONE, Key::Y),
                i.consume_key(egui::Modifiers::NONE, Key::Enter),
            ));
            ui.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Text(_))));
            let mut confirm = y_key || (enter && !perm);
            let mut cancel = esc || n_key;
            egui::Window::new("confirm-delete")
                .title_bar(false)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .fixed_size([420.0, 0.0])
                .frame(egui::Frame::new().fill(pal.bg).stroke(Stroke::new(1.0, pal.border)).corner_radius(14.0).inner_margin(Margin::same(20)))
                .show(&ctx, |ui| {
                    let what = if files.len() == 1 {
                        files[0].0.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                    } else { format!("{} files", files.len()) };
                    let head = if perm { format!("Permanently delete {what}?") } else { format!("Move {what} to trash?") };
                    ui.label(RichText::new(head).size(16.0).strong().color(if perm { pal.error } else { pal.text }));
                    ui.label(RichText::new(if perm { format!("{} - this cannot be undone.", human(total)) } else { human(total) }).color(pal.dim));
                    ui.add_space(12.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let yes = if perm { primary_button("Yes", pal.error.gamma_multiply(0.85)) } else { primary_button("Yes", pal.accent.gamma_multiply(0.7)) };
                        if ui.add(yes).clicked() { confirm = true; }
                        if ui.button("No").clicked() { cancel = true; }
                    });
                });
            if confirm {
                self.trash_pending = None;
                self.do_trash(files);
            } else if cancel {
                self.trash_pending = None;
                self.status = "delete cancelled".into();
            }
        }

        // context menu (right-click or F10): one entry, "Open with" submenu
        if let (Some(at), Some(hit)) = (self.menu_at, self.menu_hit) {
            let mime = self.menu_mime.clone();
            // photo results (they carry a score) can search for the face in them
            let face_remote = self.hit_now(hit).filter(|h| h.score.is_some()).map(|h| h.remote);
            let mut face_query: Option<String> = None;
            let mut chosen: Option<(String, Vec<PathBuf>)> = None;
            let area = egui::Area::new(egui::Id::new("ctxmenu"))
                .order(egui::Order::Foreground)
                .fixed_pos(at)
                .show(&ctx, |ui| {
                    flat_menu_style(ui.style_mut(), &pal);
                    egui::Frame::popup(ui.style()).corner_radius(12.0).inner_margin(Margin::same(6)).show(ui, |ui| {
                      ui.set_min_width(190.0);
                      ui.with_layout(egui::Layout::top_down_justified(egui::Align::LEFT), |ui| {
                        if let Some(r) = &face_remote {
                            if menu_item(ui, "Search for this face").clicked() {
                                face_query = Some(format!("/face \"@{}\"", r));
                                ui.close();
                            }
                        }
                        let cfg_menu = egui::containers::menu::MenuConfig::new().style(move |st: &mut egui::Style| flat_menu_style(st, &pal));
                        egui::containers::menu::MenuButton::new("Open with").config(cfg_menu).ui(ui, |ui| {
                          ui.set_min_width(190.0);
                          ui.with_layout(egui::Layout::top_down_justified(egui::Align::LEFT), |ui| {
                            match &mime {
                                None => { ui.label(RichText::new("not available locally").color(pal.dim)); }
                                Some(m) => {
                                    let apps = if self.menu_mixed {
                                        vec![("group-open.desktop".to_string(), "Group Open (all in one window)".to_string())]
                                    } else {
                                        self.handlers.entry(m.clone()).or_insert_with(|| handlers_for(m)).clone()
                                    };
                                    if apps.is_empty() { ui.label(RichText::new("no applications").color(pal.dim)); }
                                    for (id, name) in apps {
                                        if menu_item(ui, name).clicked() {
                                            chosen = Some((id, self.menu_paths.clone()));
                                            ui.close();
                                        }
                                    }
                                }
                            }
                          });
                        });
                      });
                    });
                });
            if let Some(q) = face_query {
                self.query = q;
                self.last_change = Instant::now() - Duration::from_millis(200);
                self.menu_at = None;
                self.menu_hit = None;
            } else if let Some((id, paths)) = chosen {
                std::thread::spawn(move || {
                    if id == "group-open.desktop" {
                        let _ = std::process::Command::new("gtk-launch").arg(&id).args(&paths).status();
                    } else {
                        // one launch per file: many viewers (zathura %U) open only the first file they are given
                        for p in &paths {
                            let _ = std::process::Command::new("gtk-launch").arg(&id).arg(p).status();
                        }
                    }
                });
                self.menu_at = None;
                self.menu_hit = None;
            } else if self.menu_fresh {
                self.menu_fresh = false;
            } else if area.response.clicked_elsewhere() {
                self.menu_at = None;
                self.menu_hit = None;
            }
        }

        // properties (Alt+Enter)
        if self.settings_open {
            let mut open = true;
            let mut changed = false;
            let mut start_rebind: Option<(&'static str, usize)> = None;
            let win_w = (ctx.content_rect().width() * 0.90 - 60.0).clamp(320.0, 1100.0);
            egui::Window::new("Settings")
                .title_bar(false)
                .min_width(win_w)
                .default_width(win_w)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .frame(egui::Frame::new().fill(pal.bg).stroke(Stroke::new(1.0, pal.border)).corner_radius(14.0).inner_margin(Margin::same(20)))
                .show(&ctx, |ui| {
                  ui.horizontal(|ui| {
                      ui.label(RichText::new("Settings").size(18.0).strong().color(pal.text));
                      ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                          if ui.add(egui::Button::new(RichText::new("✕").size(14.0)).min_size(egui::vec2(30.0, 30.0))).clicked() { open = false; }
                      });
                  });
                  egui::ScrollArea::both().min_scrolled_width(win_w).max_height((ctx.content_rect().height() - 84.0 - 2.0 * (ctx.content_rect().width() * 0.05 + 16.0)).max(200.0)).min_scrolled_height((ctx.content_rect().height() - 84.0 - 2.0 * (ctx.content_rect().width() * 0.05 + 16.0)).max(200.0)).auto_shrink([false, false]).show(ui, |ui| {
                    ui.set_min_width(win_w);
                    ui.set_max_width(win_w);
                    section_heading(ui, &pal, "Search");
                    let cmd = |ui: &mut egui::Ui, text: &str| { ui.label(RichText::new(text).monospace().size(11.0).color(pal.dim)); };
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Default exclude");
                        changed |= ui.add(egui::TextEdit::singleline(&mut self.settings.default_exclude).desired_width(300.0).margin(Margin::symmetric(10, 6)).hint_text(".dat, .rws, //mime directory, /dotfiles")).changed();
                        cmd(ui, "comma separated: .ext, //mime kind or /dotfiles, left out of every search");
                    });
                    ui.horizontal_wrapped(|ui| {
                        changed |= switch(ui, &mut self.settings.show_backup_restic, "Show restic backups").changed();
                        cmd(ui, "/show-backup-restic  /hide-backup-restic");
                    });
                    ui.horizontal_wrapped(|ui| {
                        changed |= switch(ui, &mut self.settings.show_backup_btrfs, "Show btrfs snapshots").changed();
                        cmd(ui, "/show-backup-btrfs  /hide-backup-btrfs");
                    });
                    ui.horizontal_wrapped(|ui| {
                        changed |= switch(ui, &mut self.settings.show_fts_rvt, "Content search covers Revit files (rvt rfa rte rft)").changed();
                        cmd(ui, "/show-fts-rvt  /hide-fts-rvt");
                    });
                    ui.horizontal_wrapped(|ui| {
                        changed |= switch(ui, &mut self.settings.show_fts_dwg, "Content search covers AutoCAD drawings").changed();
                        cmd(ui, "/show-fts-dwg  /hide-fts-dwg");
                    });
                    ui.horizontal_wrapped(|ui| {
                        changed |= switch(ui, &mut self.settings.preview_bottom, "Preview pane below the results (horizontal split)").changed();
                        cmd(ui, "default: beside them");
                    });
                    ui.add_space(10.0);
                    section_heading(ui, &pal, "Indexing");
                    if !self.idx_loaded {
                        self.idx_loaded = true;
                        if let Some((d, st, msg, info)) = IndexDirs::fetch() { self.idx = d; self.idx_state = st; self.idx_msg = msg; self.idx_info = info; }
                    }
                    let mut idx_changed = false;
                    ui.label(RichText::new("File names (path search)").strong().size(12.0));
                    ui.add(egui::Label::new(RichText::new("Directories walked for name search. Changes inside them show up live (fanotify); Google Drive, the NFS backups, restic and btrfs snapshots have their own sources (see the schedule below).").size(10.5).color(pal.dim)).wrap());
                    ui.label(RichText::new("Included").size(11.0).color(pal.dim));
                    idx_changed |= dir_list_editor(ui, &pal, "idx_path_add", "add a directory, e.g. ~/notes", &mut self.idx.path, &mut self.idx_path_input);
                    ui.label(RichText::new("Excluded").size(11.0).color(pal.dim));
                    idx_changed |= dir_list_editor(ui, &pal, "idx_excl_add", "add a path (~/temp) or a folder name (node_modules) to leave out", &mut self.idx.exclude, &mut self.idx_exclude_input);
                    show_config_excludes(ui, &pal, &self.idx_info);
                    ui.add_space(6.0);
                    ui.label(RichText::new("File contents (full-text search)").strong().size(12.0));
                    show_indexes(ui, &pal, &self.idx_info);
                    ui.add_space(2.0);
                    ui.add(egui::Label::new(RichText::new("Extra directories, indexed as the collection \"user-dirs\" with the indexes switched on here. The collections above are managed in collections.json and run nightly; these boxes only concern the directories listed below.").size(10.5).color(pal.dim)).wrap());
                    for (flag, label, verb) in [
                        (0, "BM25 word search", "/fts"),
                        (1, "ChromaDB semantic search (embeds on the GPU box)", "/chroma"),
                        (2, "Image contents (CLIP)", "/clip"),
                        (3, "Faces (InsightFace)", "/face"),
                    ] {
                        ui.horizontal(|ui| {
                            let b = match flag { 0 => &mut self.idx.bm25, 1 => &mut self.idx.chroma, 2 => &mut self.idx.clip, _ => &mut self.idx.face };
                            idx_changed |= switch(ui, b, label).changed();
                            cmd(ui, verb);
                        });
                    }
                    idx_changed |= dir_list_editor(ui, &pal, "idx_fts_add", "add a directory whose contents to index, e.g. ~/notes", &mut self.idx.fts, &mut self.idx_fts_input);
                    if idx_changed { self.idx.save(); }
                    ui.horizontal(|ui| {
                        let running = self.idx_state == "running";
                        if ui.add_enabled(!running, egui::Button::new("Apply and index now")).clicked() {
                            self.idx.save();
                            match IndexDirs::apply() {
                                Ok(()) => { self.idx_state = "running".into(); self.idx_msg = "starting…".into(); self.idx_polled = Instant::now() - Duration::from_secs(5); }
                                Err(e) => { self.idx_state = "error".into(); self.idx_msg = e; }
                            }
                        }
                        let col = match self.idx_state.as_str() { "error" => pal.error, "running" => pal.accent, _ => pal.dim };
                        if !self.idx_msg.is_empty() { ui.label(RichText::new(self.idx_msg.clone()).size(11.0).color(col)); }
                    });
                    if self.idx_state == "running" {
                        ui.ctx().request_repaint_after(Duration::from_secs(2));
                        if self.idx_polled.elapsed() >= Duration::from_secs(2) {
                            self.idx_polled = Instant::now();
                            if let Some((_, st, msg, info)) = IndexDirs::fetch() { self.idx_state = st; self.idx_msg = msg; self.idx_info = info; }
                        }
                    }
                    ui.add_space(8.0);
                    ui.label(RichText::new("Scheduled reindexing").strong().size(12.0));
                    ui.add(egui::Label::new(RichText::new("What keeps each index current, how often, and the logic behind it. ● = running now.").size(10.5).color(pal.dim)).wrap());
                    show_schedule(ui, &pal, &self.idx_info);
                    ui.add_space(10.0);
                    section_heading(ui, &pal, "Shortcuts");
                    egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                        egui::Grid::new("shortcuts").num_columns(2).spacing([18.0, 4.0]).show(ui, |ui| {
                            for (act, label) in ACTIONS {
                                ui.label(RichText::new(label).color(pal.text));
                                ui.horizontal(|ui| {
                                    let n = self.keys.chords(act).len();
                                    for i in 0..n {
                                        let text = if self.rebind == Some((act, i)) { "press keys…".to_string() } else { self.keys.chords(act)[i].label() };
                                        if ui.button(RichText::new(text).monospace()).clicked() { start_rebind = Some((act, i)); }
                                    }
                                    if n < 3 && ui.small_button("+").clicked() { start_rebind = Some((act, n)); }
                                });
                                ui.end_row();
                            }
                        });
                    });
                    if !self.rebind_msg.is_empty() {
                        ui.label(RichText::new(self.rebind_msg.clone()).size(11.0).color(pal.error));
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Reset shortcuts").clicked() {
                            self.keys = Keymap::defaults();
                            self.rebind = None;
                            self.rebind_msg.clear();
                            self.settings.save(&self.keys);
                        }
                        ui.add(egui::Label::new(RichText::new("Click a shortcut, then press the new keys. Esc cancels, Backspace removes it.").size(11.0).color(pal.dim)).wrap());
                    });
                    ui.add_space(8.0);
                    section_heading(ui, &pal, "Fixed keys");
                    egui::Grid::new("fixedkeys").num_columns(2).spacing([18.0, 3.0]).show(ui, |ui| {
                        for (k, v) in FIXED_KEYS {
                            ui.label(RichText::new(k).monospace().color(pal.text));
                            ui.add(egui::Label::new(RichText::new(v).color(pal.dim)).wrap());
                            ui.end_row();
                        }
                    });
                  });
                });
            if let Some(r) = start_rebind { self.rebind = Some(r); self.rebind_msg.clear(); }
            if changed {
                self.settings.save(&self.keys);
                self.send_query();
            }
            if !open { self.settings_open = false; self.rebind = None; self.idx_loaded = false; }
        }
        self.sync_appmenu(&ctx);
        if let Some(idx) = self.props {
            match self.hit_now(idx) {
                None => self.props = None,
                Some(h) => {
                    let local = local_path(&h.remote);
                    let mime = self.props_mime.clone();
                    let mut open = true;
                    egui::Window::new("Properties")
                        .open(&mut open)
                        .collapsible(false)
                        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                        .frame(egui::Frame::new().fill(pal.bg).stroke(Stroke::new(1.0, pal.border)).corner_radius(10.0).inner_margin(Margin::same(14)))
                        .show(&ctx, |ui| {
                            let row = |ui: &mut egui::Ui, k: &str, v: String| {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(format!("{k:<10}")).monospace().color(pal.dim));
                                    ui.label(RichText::new(v).monospace().color(pal.text));
                                });
                            };
                            row(ui, "name", local.file_name().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default());
                            row(ui, "folder", local.parent().map(|x| x.display().to_string()).unwrap_or_default());
                            row(ui, "size", h.size.map(human).unwrap_or_else(|| "-".into()));
                            row(ui, "modified", h.mtime.as_deref().map(short_time).unwrap_or_else(|| "-".into()));
                            row(ui, "type", mime);
                            row(ui, "source", h.remote.clone());
                            if let Some(w) = &h.winpath { row(ui, "windows", w.clone()); }
                        });
                    if !open { self.props = None; }
                }
            }
        }

        if (self.list_focus || self.snip_focus) && ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Text(_)))) {
            self.list_focus = false;
            self.snip_focus = false;
            ui.memory_mut(|m| m.request_focus(egui::Id::new("query")));
        }
        if is_fts(&self.req_q) && self.total > 0 {
            self.preview_pane(ui);
        }
        egui::Frame::new()
            .fill(pal.bg)
            .inner_margin(Margin::symmetric(6, 2))
            .show(ui, |ui| {
                // tab strip (only with more than one tab): narrow, compact
                if self.tabs.len() > 1 {
                    let mut go: Option<usize> = None;
                    let mut close: Option<usize> = None;
                    let mut newt = false;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        for i in 0..self.tabs.len() {
                            let q = if i == self.tab_cur { &self.query } else { &self.tabs[i] };
                            let full = if q.trim().is_empty() { "new".to_string() } else { q.clone() };
                            let font = egui::FontId::monospace(11.0);
                            let full_w = ui.painter().layout_no_wrap(full.clone(), font.clone(), pal.text).size().x;
                            let tab_w = (full_w + 28.0).clamp(48.0, 208.0);
                            // too long: cut the middle, "C:/ho… file.txt"
                            let t: String = if full_w + 28.0 <= tab_w { full.clone() } else {
                                let ch: Vec<char> = full.chars().collect();
                                let mut best = "…".to_string();
                                for n in (3..ch.len()).rev() {
                                    let head = (n + 1) / 2; let tail = n - head;
                                    let c: String = ch[..head].iter().collect::<String>() + "…" + &ch[ch.len() - tail..].iter().collect::<String>();
                                    if ui.painter().layout_no_wrap(c.clone(), font.clone(), pal.text).size().x <= tab_w - 26.0 { best = c; break; }
                                }
                                best
                            };
                            let on = i == self.tab_cur;
                            let (rect, resp) = ui.allocate_exact_size(egui::vec2(tab_w, 17.0), egui::Sense::click());
                            let bg = if on { pal.accent.gamma_multiply(0.22) } else if resp.hovered() { pal.text.gamma_multiply(0.10) } else { pal.text.gamma_multiply(0.05) };
                            ui.painter().rect_filled(rect, 5.0, bg);
                            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, t, egui::FontId::monospace(11.0), if on { pal.text } else { pal.dim });
                            let xr = egui::Rect::from_center_size(egui::pos2(rect.right() - 9.0, rect.center().y), egui::vec2(14.0, 14.0));
                            let xh = resp.hovered() && ui.input(|i| i.pointer.hover_pos()).map_or(false, |p| xr.contains(p));
                            if resp.hovered() { ui.painter().text(xr.center(), egui::Align2::CENTER_CENTER, "×", egui::FontId::proportional(13.0), if xh { pal.error } else { pal.dim }); }
                            if resp.clicked() {
                                if xh { close = Some(i); } else { go = Some(i); }
                            }
                            if resp.middle_clicked() { close = Some(i); }
                        }
                        let (r, resp) = ui.allocate_exact_size(egui::vec2(17.0, 17.0), egui::Sense::click());
                        if resp.hovered() { ui.painter().rect_filled(r, 5.0, pal.text.gamma_multiply(0.10)); }
                        ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, "+", egui::FontId::proportional(14.0), pal.dim);
                        if resp.clicked() { newt = true; }
                    });
                    if let Some(i) = close { self.tab_close(&ctx, i); }
                    else if let Some(i) = go { self.tab_switch(&ctx, i); }
                    else if newt { self.tab_new(&ctx); }
                }
                // search row, closed off from the results by a single rule
                let row = egui::Frame::new()
                    .inner_margin(Margin::symmetric(4, 2))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if self.cursor_end {
                                // programmatic completion: park the caret after the inserted text
                                self.cursor_end = false;
                                let id = egui::Id::new("query");
                                if let Some(mut st) = egui::TextEdit::load_state(ui.ctx(), id) {
                                    let c = egui::text::CCursor::new(self.query.chars().count());
                                    st.cursor.set_char_range(Some(egui::text::CCursorRange::one(c)));
                                    st.store(ui.ctx(), id);
                                }
                            }
                            // zsh-autosuggestions style: greyed-out rest of the newest history entry that
                            // starts with what is typed; Right / End / Ctrl+F at the end of the text takes it
                            let qid = egui::Id::new("query");
                            let at_end = egui::TextEdit::load_state(ui.ctx(), qid)
                                .and_then(|st| st.cursor.char_range())
                                .map_or(true, |c| c.primary.index.0 >= self.query.chars().count());
                            let ghost = if at_end && !self.list_focus && !self.popup && !self.hist_popup {
                                self.suggestion()
                            } else { String::new() };
                            if !ghost.is_empty() {
                                let take = ui.input_mut(|i| {
                                    i.consume_key(egui::Modifiers::NONE, Key::ArrowRight)
                                        | i.consume_key(egui::Modifiers::NONE, Key::End)
                                        | i.consume_key(egui::Modifiers::CTRL, Key::F)
                                });
                                if take {
                                    self.query.push_str(&ghost);
                                    self.last_change = Instant::now();
                                    self.cursor_end = true;
                                }
                            }
                            let bold_family = FontFamily::Name("bold".into());
                            let mut layouter = |ui: &egui::Ui, text: &dyn egui::TextBuffer, wrap: f32| {
                                let font = egui::TextStyle::Body.resolve(ui.style());
                                let mut job = query_job(text.as_str(), &font, &bold_family, &pal);
                                job.wrap.max_width = wrap;
                                ui.fonts_mut(|f| f.layout_job(job))
                            };
                            let out = egui::TextEdit::singleline(&mut self.query)
                                .id(qid)
                                .layouter(&mut layouter)
                                .frame(egui::Frame::NONE)
                                .text_color(pal.text)
                                .desired_width(f32::INFINITY)
                                .font(egui::TextStyle::Body)
                                .show(ui);
                            let r = out.response;
                            if !ghost.is_empty() && !self.cursor_end && r.has_focus() {
                                let font = egui::TextStyle::Body.resolve(ui.style());
                                let pos = out.galley_pos + egui::vec2(out.galley.rect.width(), 0.0);
                                ui.painter().text(pos, egui::Align2::LEFT_TOP, &ghost, font, pal.dim.gamma_multiply(0.7));
                            }
                            if r.changed() {
                                self.last_change = Instant::now();
                            }
                            // any press on the box (a drag-select or double click is not always a "click") gives it the keys back,
                            // or Left/Right would still move the result selection while the caret blinks here
                            if r.clicked() || r.drag_started() || r.is_pointer_button_down_on() { self.list_focus = false; self.snip_focus = false; }
                            // keep focus here unless the list was focused on purpose
                            if !self.list_focus && !self.snip_focus && !r.has_focus() { r.request_focus(); }
                        });
                    });
                let y = row.response.rect.bottom() + 2.0;
                // the line under the search box is the focus cue: accent while the box has the keys, plain otherwise
                let box_keys = !self.list_focus && !self.snip_focus && self.path_pane.is_none() && self.face_pane.is_none();
                ui.painter().hline(row.response.rect.left()..=row.response.rect.right(), y,
                    if box_keys { Stroke::new(2.0, pal.accent) } else { Stroke::new(1.0, pal.border) });
                ui.add_space(4.0);

                if self.hist_popup {
                    let items = self.hist_matches();
                    ui.add_space(4.0);
                    egui::Frame::new()
                        .fill(pal.bg)
                        .stroke(Stroke::new(1.0, pal.accent.gamma_multiply(0.6)))
                        .corner_radius(6.0)
                        .inner_margin(Margin::symmetric(6, 4))
                        .show(ui, |ui| {
                            if items.is_empty() {
                                ui.label(RichText::new("no matching searches").color(pal.dim).size(11.0));
                            }
                            for (i, q) in items.iter().enumerate() {
                                let sel = self.hist_picked && i == self.hist_sel;
                                ui.label(RichText::new(q).monospace().size(12.0)
                                    .color(if sel { pal.accent } else { pal.text }));
                            }
                        });
                }
                if self.popup && !self.cands.is_empty() {
                    ui.add_space(2.0);
                    egui::Frame::new()
                        .fill(pal.bg)
                        .stroke(Stroke::new(1.0, pal.accent.gamma_multiply(0.6)))
                        .corner_radius(5.0)
                        .inner_margin(Margin::symmetric(5, 2))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            ui.spacing_mut().interact_size.y = 13.0;      // rows are as tall as their text, no extra line gap
                            // a window of rows that follows the selection, so a long list scrolls instead of being cut off
                            let first = (self.cand_sel + 1).saturating_sub(14);
                            for (i, (rep, label)) in self.cands.iter().enumerate().skip(first).take(14) {
                                let sel = i == self.cand_sel;
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(rep.trim_end()).monospace().size(11.5).color(if sel { pal.accent } else { pal.text }));
                                    ui.label(RichText::new(label).color(pal.dim).size(10.5));
                                });
                            }
                        });
                }
                ui.add_space(4.0);

                if let Some(p) = self.path_pane.as_ref() {
                    let (total, sel, pages) = (p.total, p.sel, p.pages.clone());
                    let mut want: Vec<usize> = Vec::new();
                    let mut chosen: Option<usize> = None;
                    egui::Frame::new().fill(pal.bg).stroke(Stroke::new(1.0, pal.border)).corner_radius(6.0)
                        .inner_margin(Margin::same(6)).show(ui, |ui| {
                            if total == 0 {
                                ui.label(RichText::new("no folders match").color(pal.dim).size(11.0));
                            }
                            egui::ScrollArea::vertical().max_height(220.0).auto_shrink([false, false])
                                .show_rows(ui, 18.0, total, |ui, range| {
                                    for i in range {
                                        match pages.get(&(i / PATH_PAGE)).and_then(|v| v.get(i % PATH_PAGE)) {
                                            Some(s) => {
                                                if ui.selectable_label(i == sel, RichText::new(s).monospace().size(12.0)).clicked() {
                                                    chosen = Some(i);
                                                }
                                            }
                                            None => {
                                                want.push(i / PATH_PAGE);
                                                ui.label(RichText::new("…").color(pal.dim));
                                            }
                                        }
                                    }
                                });
                        });
                    want.sort();
                    want.dedup();
                    if let Some(p) = self.path_pane.as_mut() {
                        for page in want { request_path_page(p, page); }
                        if let Some(i) = chosen {
                            if let Some(value) = p.pages.get(&(i / PATH_PAGE)).and_then(|v| v.get(i % PATH_PAGE)).cloned() {
                                let shown = if value.contains(' ') { format!("\"{value}\"") } else { value };
                                let start = p.start;
                                self.query = format!("{}{} ", &self.query[..start], shown);
                                self.last_change = Instant::now() - Duration::from_millis(400);
                                self.cursor_end = true;
                                self.path_pane = None;
                            }
                        }
                    }
                    ui.add_space(4.0);
                }
                if let Some(p) = self.face_pane.as_ref() {
                    let (items, sel, loading, scroll) = (p.items.clone(), p.sel, p.loading, p.scroll_pending);
                    let mut chosen: Option<usize> = None;
                    let cell = 96.0;
                    let gap = 6.0;
                    let pitch = cell + gap;
                    let cols = ((ui.available_width() - 16.0) / pitch).floor().max(1.0) as usize;
                    let rows = items.len().div_ceil(cols);
                    egui::Frame::new().fill(pal.bg).stroke(Stroke::new(1.0, pal.border)).corner_radius(6.0)
                        .inner_margin(Margin::same(8)).show(ui, |ui| {
                            if loading {
                                ui.label(RichText::new("loading faces…").color(pal.dim).size(11.0));
                            } else if items.is_empty() {
                                ui.label(RichText::new("no faces indexed").color(pal.dim).size(11.0));
                            }
                            ui.spacing_mut().item_spacing = egui::vec2(gap, gap);
                            let mut area = egui::ScrollArea::vertical().max_height(300.0).auto_shrink([false, false]);
                            if scroll {
                                area = area.vertical_scroll_offset(((sel / cols) as f32 * pitch - 120.0).max(0.0));
                            }
                            area.show_rows(ui, pitch, rows, |ui, range| {
                                for row in range {
                                    ui.horizontal(|ui| {
                                        for c in 0..cols {
                                            let i = row * cols + c;
                                            let Some((_, thumb)) = items.get(i) else { break };
                                            let (rect, resp) = ui.allocate_exact_size(egui::vec2(cell, cell), egui::Sense::click());
                                            if let Some(tex) = self.texture(&ctx, thumb) {
                                                egui::Image::new(&tex).fit_to_exact_size(rect.size()).paint_at(ui, rect);
                                            }
                                            if i == sel {
                                                ui.painter().rect_stroke(rect.expand(2.0), 4.0, Stroke::new(2.0, pal.accent), egui::StrokeKind::Outside);
                                            }
                                            if resp.clicked() { chosen = Some(i); }
                                        }
                                    });
                                }
                            });
                        });
                    if let Some(p) = self.face_pane.as_mut() {
                        p.cols = cols;
                        p.scroll_pending = false;
                    }
                    if let Some(i) = chosen {
                        if let Some(p) = self.face_pane.take() {
                            if let Some((id, _)) = p.items.get(i) {
                                self.query = format!("{}/face \"@{}\" ", p.prefix, id);
                                self.last_change = Instant::now() - Duration::from_millis(400);
                                self.cursor_end = true;
                            }
                        }
                    }
                    ui.add_space(4.0);
                }
                // results list
                if self.total > 0 && !grid {
                    let (hr, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 18.0), egui::Sense::hover());
                    // same left edge as the rows: thumbnail (6 px margin) + gap
                    let frac = self.col_frac;
                    let left = hr.left() + 6.0 + self.thumb + 12.0;
                    let c = cols(left, hr.right(), &frac, show_score, nx);
                    let hf = egui::FontId::monospace(10.0);
                    let cur_sort = parse_sort(&self.query).1;
                    let mut columns: Vec<(&str, f32, &str)> = vec![
                        ("name", c.name_x, "NAME"),
                        ("path", c.path_x, "PATH"),
                        ("size", c.size_r, "SIZE"),
                        ("pages", c.pages_x, "#P"),
                        ("date", c.date_x, "MODIFIED"),
                    ];
                    if show_score { columns.push(("score", c.score_r, "SCORE")); }
                    for (k, name) in extra_cols.iter().enumerate() {
                        ui.painter().text(egui::pos2(c.extra_x + k as f32 * EXTRA_W, hr.top() + 2.0), egui::Align2::LEFT_TOP, name.to_uppercase(), hf.clone(), pal.dim);
                    }
                    let mut header_hint: Option<&str> = None;
                    for (key, x, label) in &columns {
                        let rect = egui::Rect::from_min_max(egui::pos2(*x, hr.top()), egui::pos2(*x + 40.0, hr.bottom()));
                        let resp = ui.interact(rect, egui::Id::new(("hdr", *key)), egui::Sense::click());
                        let primary = cur_sort.explicit && cur_sort.keys.first().map(String::as_str) == Some(*key);
                        // a further key of /s/a,b,... (tie-breaker) gets the arrow in the text colour, not the accent
                        let secondary = !primary && cur_sort.explicit && cur_sort.keys.iter().skip(1).any(|k| k == *key);
                        let arrow = if primary || secondary { if cur_sort.desc { " ▼" } else { " ▲" } } else { "" };
                        ui.painter().text(egui::pos2(*x, hr.top() + 2.0), egui::Align2::LEFT_TOP,
                            format!("{label}{arrow}"), hf.clone(),
                            if primary { pal.accent } else if secondary { pal.text } else { pal.dim });
                        if resp.hovered() && *key == "pages" { header_hint = Some("number of pages (PDFs)"); }
                        if resp.clicked() && *key != "score" { self.set_sort(key); }
                    }
                    // header hint, drawn like the usage panel's: at once (no tooltip delay), a small box beside the cursor
                    if let (Some(text), Some(p)) = (header_hint, ui.ctx().pointer_hover_pos()) {
                        egui::Area::new(egui::Id::new("header_hint")).order(egui::Order::Tooltip)
                            .fixed_pos(p + egui::vec2(12.0, 16.0)).interactable(false)
                            .show(ui.ctx(), |ui| {
                                egui::Frame::new().fill(pal.bg).stroke(egui::Stroke::new(1.0, pal.border))
                                    .corner_radius(3.0).inner_margin(egui::Margin::symmetric(4, 2))
                                    .show(ui, |ui| { ui.label(RichText::new(text).monospace().size(10.0).color(pal.text)); });
                            });
                    }
                    // drag handles on the boundaries between columns: move width from one column to its neighbour
                    let total = (hr.right() - left).max(1.0);
                    let bounds = [c.path_x, c.size_r, c.date_x, c.score_r];
                    for i in 0..4 {
                        let x = bounds[i];
                        let rect = egui::Rect::from_min_max(egui::pos2(x - 4.0, hr.top()), egui::pos2(x + 4.0, hr.bottom()));
                        let resp = ui.interact(rect, egui::Id::new(("colsep", i)), egui::Sense::drag());
                        if resp.hovered() || resp.dragged() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                        }
                        if resp.dragged() {
                            let d = resp.drag_delta().x / total;
                            let a = self.col_frac[i] + d;
                            let b = self.col_frac[i + 1] - d;
                            if a >= MIN_FRAC && b >= MIN_FRAC {
                                self.col_frac[i] = a;
                                self.col_frac[i + 1] = b;
                            }
                        }
                        if resp.drag_stopped() { self.save_sort(); }
                    }
                }
                // the status line is its own bottom panel, so the list gets exactly the rest of the height (no blank line under it)
                egui::Panel::bottom("statusline").frame(egui::Frame::NONE).show_separator_line(false).resizable(false).show_inside(ui, |ui| {
                    ui.add_space(3.0);
                    if self.busy {
                        const SPIN: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];
                        let t = self.busy_since.elapsed();
                        let what = if is_fts(&self.last_sent) { "searching file contents" } else { "searching" };
                        let old = if self.total > 0 { " · showing the previous results" } else { "" };
                        ui.label(RichText::new(format!("{} {what}… {}s{old}", SPIN[(t.as_millis() / 100) as usize % 8], t.as_secs()))
                            .color(pal.accent).size(11.0));
                    } else {
                        ui.label(
                            RichText::new({
                                let mut line = format!("{} shown", group_digits(if self.group_active() { self.server_total } else { self.total }));
                                if self.group_active() {
                                    line.push_str(&format!(" · {} groups", self.gfull.iter().filter(|e| matches!(e, group::Entry::Header { depth: 0, .. })).count()));
                                    if !self.gnote.is_empty() { line.push_str(&format!(" · {}", self.gnote)); }
                                }
                                if let (Some(st), true) = (&self.stats, self.total > 0) {
                                    line.push_str(&format!(" · {}{}", if st.approx { "≈ " } else { "" }, human_size(st.size)));
                                    if let (Some(a), Some(b)) = (&st.dmin, &st.dmax) {
                                        line.push_str(&if a == b { format!(" · {a}") } else { format!(" · {a} → {b}") });
                                    }
                                    if !st.kinds.is_empty() {
                                        let k: Vec<String> = st.kinds.iter().filter(|(n, _)| n != "no ext").map(|(n, c)| format!("{n} {}", group_digits(*c))).collect();
                                        if !k.is_empty() { line.push_str(&format!(" · {}", k.join(", "))); }
                                    }
                                }
                                line
                            })
                                .color(pal.dim).size(11.0),
                        );
                    }
                });
                let frac = self.col_frac;
                let mut clicked: Option<(usize, bool)> = None;
                let mut dbl = false;
                let mut right_at: Option<egui::Pos2> = None;
                let mut right_hit: Option<usize> = None;
                if grid {
                    let mut grid_right: Option<(usize, egui::Pos2)> = None;
                    self.grid_view(ui, &ctx, &mut clicked, &mut dbl, &mut grid_right);
                    if let Some((hit, at)) = grid_right {
                        right_hit = Some(hit);
                        right_at = Some(at);
                    }
                } else {
                self.results_h = ui.available_height() - 2.0;
                // one line per result: the row is just tall enough for the thumbnail and text
                let row_h = (self.thumb + 4.0).max(20.0);
                let mut area = egui::ScrollArea::vertical()
                    .max_height(ui.available_height() - 2.0)
                    .auto_shrink([false, false]);
                let sig = (2u8, 0usize, row_h as u32);
                if sig != self.view_sig {
                    let sl = if self.group_active() { self.gslot_of_v.get(self.anchor_v).copied().unwrap_or(0) } else { self.anchor_v };
                    self.list_off = ((sl as f32 + self.anchor_dy) * row_h - self.results_h / 2.0).max(0.0);
                    area = area.vertical_scroll_offset(self.list_off);
                }
                if self.scroll_pending {
                    // keep the list still while the selection moves inside the view; scroll just enough when it leaves, and only
                    // a jump (Home, End, PageUp/Down, a new query) re-centres. The offset is clamped to the real range: asking
                    // for more at the bottom made the whole list shake on every key press.
                    let view_h = ui.available_height() - 2.0;
                    let n_slots = if self.group_active() { self.gvis.len() } else { self.total };
                    let sel_slot = if self.group_active() { self.sel_slot() } else { self.selected };
                    let max_off = (n_slots as f32 * row_h - view_h).max(0.0);
                    let (top, bottom, off) = (sel_slot as f32 * row_h, (sel_slot + 1) as f32 * row_h, self.list_off);
                    let new = if top < off - row_h || bottom > off + view_h + row_h { Some(top - view_h * 0.4) }
                        else if top < off { Some(top) }
                        else if bottom > off + view_h { Some(bottom - view_h) }
                        else { None };
                    if let Some(n) = new { area = area.vertical_scroll_offset(n.clamp(0.0, max_off)); }
                }
                ui.spacing_mut().item_spacing.y = 0.0;
                let grouped = self.group_active();
                let n_slots = if grouped { self.gvis.len() } else { self.total };
                let area_out = area.show_rows(ui, row_h, n_slots, |ui, range| {
                        if grouped {
                            let vs: Vec<usize> = range.clone().filter_map(|sl| self.gslot_v[sl]).collect();
                            if let (Some(a), Some(b)) = (vs.first(), vs.last()) { self.ensure_rows(*a, *b); }
                        } else {
                            self.ensure_rows(range.start, range.end.saturating_sub(1));
                        }
                        let thumb = self.thumb;
                        let terms = query_terms(&self.last_sent);
                        // sticky headers: the groups enclosing the first fully visible row stay pinned at the top
                        let (list_left, list_w, clip_top, first_top) = (ui.cursor().left(), ui.available_width(), ui.clip_rect().top(), ui.cursor().top());
                        let first_full = if first_top < clip_top - 0.5 { range.start + 1 } else { range.start };
                        let stack = if grouped { self.sticky_stack(first_full) } else { Vec::new() };
                        let range_end = range.end;
                        let range_start = range.start;
                        for slot in range {
                            let idx = if grouped {
                                match self.gslot_v[slot] {
                                    Some(v) => v,
                                    None => {
                                        let (hr, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), row_h), egui::Sense::hover());
                                        if slot < first_full { continue; }   // pinned at the top instead
                                        let c = cols(hr.left() + 6.0 + thumb + 12.0, hr.right(), &frac, show_score, nx);
                                        self.group_header(ui, hr, slot, Some((c.path_x, c.size_r, c.pages_x)));
                                        continue;
                                    }
                                }
                            } else { slot };
                            let Some(h) = self.hit(idx).cloned() else {
                                ui.allocate_exact_size(egui::vec2(ui.available_width(), row_h), egui::Sense::hover());
                                continue;
                            };
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), row_h),
                                egui::Sense::click(),
                            );
                            let selected = self.in_selection(idx);
                            if !selected && !ui.is_rect_visible(rect) { continue; }
                            if selected {
                                // focus cue: a focused list gets a strong fill + outline (Delete / Ctrl+X act on it);
                                // otherwise the selection is only faintly marked and those keys are inert
                                let foc = self.list_focus;
                                ui.painter().rect_filled(rect, 6.0, pal.accent.gamma_multiply(if foc { 0.28 } else { 0.07 }));
                                if foc { ui.painter().rect_stroke(rect, 6.0, Stroke::new(1.5, pal.accent), egui::StrokeKind::Inside); }
                                ui.painter().rect_filled(
                                    egui::Rect::from_min_size(rect.min, egui::vec2(3.0, rect.height())),
                                    1.0,
                                    if foc { pal.accent } else { pal.border },
                                );
                            } else if resp.hovered() {
                                ui.painter().rect_filled(rect, 6.0, pal.accent.gamma_multiply(0.08));   // faint hover highlight
                            }
                            let thumb_rect = egui::Rect::from_min_size(
                                rect.min + egui::vec2(6.0, (row_h - thumb) / 2.0),
                                egui::vec2(thumb, thumb),
                            );
                            match self.texture(&ctx, &h.thumb) {
                                Some(t) => {
                                    egui::Image::new(&t).paint_at(ui, fit_rect(thumb_rect, t.size_vec2()));
                                }
                                None => {
                                    ui.painter().rect_filled(thumb_rect, 4.0, pal.border.gamma_multiply(0.5));
                                }
                            }
                            let c = cols(thumb_rect.right() + 12.0, rect.right(), &frac, show_score, nx);
                            let y = rect.center().y;
                            let short = short_name(&h.remote);
                            let (dir, base) = split_dir(&short);
                            let dir = win_display(&dir);
                            let txt = if selected { pal.text } else { pal.text.gamma_multiply(0.85) };
                            let dim = pal.dim;
                            let painter = ui.painter();
                            let name_font = egui::FontId::monospace(13.0);
                            let dir_font = egui::FontId::monospace(11.0);
                            let base = fit_text(ui, &base, &name_font, (c.path_x - c.name_x - 8.0).max(0.0));
                            let dir = fit_text(ui, &dir, &dir_font, (c.path_r - c.path_x - 8.0).max(0.0));
                            let name_clip = egui::Rect::from_min_max(egui::pos2(c.name_x, rect.top()), egui::pos2(c.path_x - 4.0, rect.bottom()));
                            let name_galley = painter.layout_job(name_job(&base, &terms, &egui::FontId::monospace(13.0), txt));
                            painter.with_clip_rect(name_clip).galley(egui::pos2(c.name_x, y - name_galley.size().y / 2.0), name_galley, txt);
                            let path_clip = egui::Rect::from_min_max(egui::pos2(c.path_x, rect.top()), egui::pos2(c.path_r - 4.0, rect.bottom()));
                            painter.with_clip_rect(path_clip).text(egui::pos2(c.path_x, y), egui::Align2::LEFT_CENTER, dir, egui::FontId::monospace(11.0), dim);
                            if let Some(sz) = h.size {
                                painter.text(egui::pos2(c.size_r, y), egui::Align2::LEFT_CENTER, human_size(sz), egui::FontId::monospace(11.0), dim);
                            }
                            if let Some(n) = h.pages {
                                painter.text(egui::pos2(c.pages_x, y), egui::Align2::LEFT_CENTER, n.to_string(), egui::FontId::monospace(11.0), dim);
                            }
                            if let Some(t) = &h.mtime {
                                painter.text(egui::pos2(c.date_x, y), egui::Align2::LEFT_CENTER, short_time(t), egui::FontId::monospace(11.0), dim);
                            }
                            if let (true, Some(s)) = (show_score, h.score) {
                                painter.text(egui::pos2(c.score_r, y), egui::Align2::LEFT_CENTER, format!("{s:.2}"), egui::FontId::monospace(12.0), pal.accent);
                            }
                            for (k, name) in extra_cols.iter().enumerate() {
                                if let Some(v) = h.attrs.get(name) {
                                    let x = c.extra_x + k as f32 * EXTRA_W;
                                    let clip = egui::Rect::from_min_max(egui::pos2(x, rect.top()), egui::pos2(x + EXTRA_W - 6.0, rect.bottom()));
                                    painter.with_clip_rect(clip).text(egui::pos2(x, y), egui::Align2::LEFT_CENTER, v, egui::FontId::monospace(11.0), dim);
                                }
                            }
                            if selected {
                            }
                            let shift = ui.input(|i| i.modifiers.shift);
                            self.row_rects.insert(idx, rect);
                            if resp.clicked() { clicked = Some((idx, shift)); }
                            if resp.double_clicked() { dbl = true; clicked = Some((idx, false)); }
                            if resp.secondary_clicked() {
                                right_at = ui.input(|i| i.pointer.interact_pos());
                                right_hit = Some(idx);
                            }
                        }
                        for (j, &(hs, d)) in stack.iter().enumerate() {
                            let slot_y = |sl: usize| first_top + (sl as f32 - range_start as f32) * row_h;
                            let next_y = (first_full..range_end).find(|&sl| matches!(&self.gvis[sl], group::Entry::Header { depth, .. } if *depth as usize <= d))
                                .map(slot_y);
                            let mut y = clip_top + j as f32 * row_h;
                            if let Some(ny) = next_y { y = y.min(ny - row_h); }
                            let hr = egui::Rect::from_min_size(egui::pos2(list_left, y), egui::vec2(list_w, row_h));
                            ui.painter().rect_filled(hr, 0.0, pal.bg);
                            let c = cols(hr.left() + 6.0 + thumb + 12.0, hr.right(), &frac, show_score, nx);
                            self.group_header(ui, hr, hs, Some((c.path_x, c.size_r, c.pages_x)));
                        }
                        if self.total == 0 && !self.busy {
                            ui.add_space(20.0);
                            ui.label(RichText::new("no matches").color(pal.dim));
                        }
                    });
                self.list_off = area_out.state.offset.y;
                self.view_sig = sig;
                let c = (self.list_off + self.results_h / 2.0) / row_h;
                let top_slot = c.floor() as usize;
                self.anchor_dy = c.fract();
                self.anchor_v = if grouped {
                    (top_slot..self.gvis.len()).find_map(|sl| self.gslot_v[sl]).unwrap_or(self.anchor_v)
                } else { top_slot };
                }
                if let Some(id) = self.pending_fold.take() { self.toggle_group(&id); }
                if let (Some(hit), Some(at)) = (right_hit, right_at) {
                    // right-click on a row outside the selection selects just that row first
                    if !self.in_selection(hit) { self.anchor = None; self.selected = hit; }
                    self.open_menu(at, hit);
                    self.menu_fresh = true;
                    self.status = "context menu".into();
                }
                if let Some((i, extend)) = clicked { self.move_cursor(i, extend); self.list_focus = true; }
                if dbl { self.open_selected(); }

            });

        self.scroll_pending = false;
        // keep polling so thumbnails and results appear without input
        ctx.request_repaint_after(Duration::from_millis(120));
    }
}

static STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

fn main() -> eframe::Result {
    let _ = STARTED.set(Instant::now());
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("images")
            .with_inner_size([760.0, 620.0])
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top(),
        ..Default::default()
    };
    let result = eframe::run_native("images", opts, Box::new(|cc| Ok(Box::new(App::new(cc)))));
    let _ = std::fs::remove_file(appmenu_socket_path());
    result
}

#[cfg(test)]
mod sort_tests {
    use super::parse_sort;
    fn p(q: &str) -> (String, String, bool) { let (r, s) = parse_sort(q); (r, s.keys.join(","), s.desc) }
    #[test]
    fn grammar() {
        // keys token + optional direction token (2026-11-21); descending is the default direction
        assert_eq!(p("cat"), ("cat".into(), "date".into(), true));
        assert_eq!(p("cat /s size desc"), ("cat".into(), "size".into(), true));
        assert_eq!(p("cat /s size asc"), ("cat".into(), "size".into(), false));
        assert_eq!(p("/s date-modified /s size"), ("".into(), "date,size".into(), true));
        assert_eq!(p("/sort dm,size de x"), ("x".into(), "date,size".into(), true));
        assert_eq!(p("/s name blender"), ("blender".into(), "name".into(), true));
        assert_eq!(p("/s name asc blender"), ("blender".into(), "name".into(), false));
        assert_eq!(p("/s nonsense //name a"), ("//name a".into(), "date".into(), true));
        assert_eq!(p("/s size \"a  /s name\" b"), ("\"a  /s name\" b".into(), "size".into(), true));
        assert_eq!(p("/s size \"asc\""), ("\"asc\"".into(), "size".into(), true));
        assert_eq!(p("/s \"size\""), ("\"size\"".into(), "date".into(), true));
        assert_eq!(p("/s !size"), ("!size".into(), "date".into(), true));
        assert_eq!(p("/s"), ("".into(), "date".into(), true));
        assert_eq!(p("!//path /etc"), ("!//path /etc".into(), "date".into(), true));
        assert_eq!(p("!//path /sort /s size"), ("!//path /sort".into(), "size".into(), true));
        assert_eq!(p("//path /etc"), ("//path /etc".into(), "date".into(), true));
        assert_eq!(p("//path / /sort dm asc"), ("//path /".into(), "date".into(), false));
        assert_eq!(p("//path /sort /s size"), ("//path /sort".into(), "size".into(), true));
        // legacy glued spelling still works, and its direction is positional (a following word is a plain word)
        assert_eq!(p("/s/size desc x"), ("desc x".into(), "size".into(), true));
        assert_eq!(p("/s/size/asc x"), ("x".into(), "size".into(), false));
        assert_eq!(p("/sort/dm/asc"), ("".into(), "date".into(), false));
    }
}

#[cfg(test)]
mod highlight_tests {
    use super::command_spans;
    fn words(q: &str) -> Vec<&str> { command_spans(q).into_iter().map(|(s, e)| &q[s..e]).collect() }

    #[test]
    fn only_real_commands() {
        assert_eq!(words("/mnt/backups/office/corpus/alpha/01 WIP/"), Vec::<&str>::new());
        assert_eq!(words("/fts part3-books cdm"), vec!["/fts"]);
        assert_eq!(words("/chroma/proj digital twin //mime pdf"), vec!["/chroma/proj", "//mime"]);
        assert_eq!(words("report /dotfiles /show-backup-restic"), vec!["/dotfiles", "/show-backup-restic"]);
        assert_eq!(words("/fts/part3 cdm //mime pdf /s size"), vec!["/fts/part3", "//mime", "/s"]);
        assert_eq!(words("//path /etc /sort"), vec!["//path", "/sort"]);
        assert_eq!(words("!//path /x \"/fts no\" /rv"), vec!["//path"]);
        assert_eq!(words("/fvv /nonsense //bogus"), Vec::<&str>::new());
    }
}

#[cfg(test)]
mod content_verb_tests {
    use super::is_fts;

    #[test]
    fn content_search_is_recognised_anywhere_in_the_query() {
        assert!(is_fts("/fts masonry"));
        assert!(is_fts("alpha road /fts masonry support angle"));
        assert!(is_fts("alpha //ext .pdf /fts/corpus-alpha angle"));
        assert!(is_fts("report /chroma/proj digital twin"));
        assert!(!is_fts("alpha road masonry"));
        assert!(!is_fts("//path /fts"));
        assert!(!is_fts("/ftsx notes"));
        assert!(!is_fts("/clip brick"));
    }
}

#[cfg(test)]
mod keymap_tests {
    use super::*;

    #[test]
    fn default_chords_round_trip_through_their_text_form() {
        let km = Keymap::defaults();
        for (act, _) in ACTIONS {
            assert!(!km.chords(act).is_empty(), "{act} has no default");
            for c in km.chords(act) {
                assert_eq!(Chord::parse(&c.label()), Some(*c), "{} does not round trip", c.label());
                assert!(km.conflict(*c, act).is_none(), "{} is bound twice", c.label());
            }
        }
    }

    #[test]
    fn user_text_forms_parse() {
        for (text, ctrl, alt, shift) in [("Ctrl+Shift+K", true, false, true), ("alt+enter", false, true, false), ("F4", false, false, false)] {
            let c = Chord::parse(text).unwrap_or_else(|| panic!("{text} did not parse"));
            assert_eq!((c.ctrl, c.alt, c.shift), (ctrl, alt, shift), "{text}");
        }
        assert!(Chord::parse("Ctrl+").is_none());
    }
}

#[cfg(test)]
mod column_completion_tests {
    use super::*;

    #[test]
    fn column_verbs_complete_described_types() {
        let mut f: FacetsReply = serde_json::from_str("{}").unwrap();
        f.columns = vec!["name".into(), "owner".into(), "project".into()];
        f.column_info.insert("project".into(), "1,200 files".into());
        for verb in ["/at", "/rt", "/ft", "/add-type"] {
            let (start, c) = completions(&format!("foo {verb} "), &f, &[]);
            assert_eq!(start, format!("foo {verb} ").len());
            // /at offers only what is not shown yet (name is a default column); /rt and /ft list everything
            assert_eq!(c.len(), if verb == "/rt" || verb == "/ft" { 3 } else { 2 }, "{verb}");
            assert!(c.iter().any(|(r, l)| r == "project " && l == "1,200 files"), "{verb}: {c:?}");
        }
        let (_, c) = completions("/at owner /at ", &f, &[]);
        assert_eq!(c.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), vec!["project "]);
        let (_, c) = completions("/rt name /at ", &f, &[]);
        assert_eq!(c.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), vec!["name ", "owner ", "project "]);
        let (_, c) = completions("/at owner,pro", &f, &[]);
        assert_eq!(c, vec![("owner,project ".to_string(), "1,200 files".to_string())]);
    }
}

#[cfg(test)]
mod cols_tests {
    use super::*;

    #[test]
    fn fixed_width_columns_never_overflow_the_list() {
        for width in [200.0_f32, 300.0, 420.0, 520.0, 700.0, 1000.0] {
            for show_score in [false, true] {
                for f in [DEFAULT_COLS, [0.10, 0.20, 0.04, 0.04, 0.04], [0.5, 0.1, 0.1, 0.2, 0.1]] {
                    let c = cols(10.0, 10.0 + width, &f, show_score, 0);
                    let end = if show_score { c.score_r + SCORE_MIN_W } else { c.score_r };
                    assert!(c.date_x - c.size_r >= SIZE_MIN_W - 0.01, "size column too narrow at {width}");
                    assert!(c.score_r - c.date_x >= DATE_MIN_W - 0.01, "date column too narrow at {width}");
                    assert!(c.path_x > c.name_x && c.path_r > c.path_x, "name/path collapsed at {width}");
                    if width >= 500.0 {
                        assert!(end <= 10.0 + width + 0.5, "columns run past the list at {width} (score {show_score}): {end}");
                    }
                }
            }
        }
    }
}

/// The largest rect with the image's own proportions that fits `cell`, centred in it.
fn fit_rect(cell: egui::Rect, tex: egui::Vec2) -> egui::Rect {
    if tex.x <= 0.0 || tex.y <= 0.0 { return cell; }
    let k = (cell.width() / tex.x).min(cell.height() / tex.y);
    egui::Rect::from_center_size(cell.center(), tex * k)
}

#[cfg(test)]
mod dsl_conformance {
    //! The shared DSL conformance vectors (~/.config/dsl/tests.json, query-dsl.md): the sort-key expansion of
    //! `parse_sort` and the direction words must agree with every other implementation.
    use super::*;

    fn vectors() -> serde_json::Value {
        let path = std::env::var("HOME").unwrap() + "/.config/dsl/tests.json";
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn sort_key_expansion() {
        let t = vectors();
        for c in t["impl"]["images-sort"]["cases"].as_array().unwrap() {
            let want: Vec<&str> = c["expect"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
            assert_eq!(resolve_sort_fields(c["keys"].as_str().unwrap()), want, "keys {}", c["keys"]);
        }
    }

    #[test]
    fn raw_tokens() {
        let t = vectors();
        for c in t["splitraw"].as_array().unwrap() {
            let want: Vec<&str> = c["expect"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
            assert_eq!(tokenize(c["query"].as_str().unwrap()), want, "query {}", c["query"]);
        }
    }

    #[test]
    fn parse_sort_vectors() {
        let t = vectors();
        for c in t["impl"]["images-parse-sort"]["cases"].as_array().unwrap() {
            let (rest, spec) = parse_sort(c["query"].as_str().unwrap());
            let e = c["expect"].as_array().unwrap();
            let keys: Vec<&str> = e[1].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
            assert_eq!(rest, e[0].as_str().unwrap(), "rest of {}", c["query"]);
            assert_eq!(spec.keys, keys, "keys of {}", c["query"]);
            assert_eq!(spec.desc, e[2].as_bool().unwrap(), "desc of {}", c["query"]);
            assert_eq!(spec.explicit, e[3].as_bool().unwrap(), "explicit of {}", c["query"]);
        }
    }

    fn parsed_json(p: &Option<group::Parsed>) -> serde_json::Value {
        match p {
            None => serde_json::Value::Null,
            Some(p) => serde_json::json!({ "specs": p.specs.iter().map(|s| serde_json::json!({ "name": s.name, "bucket": s.bucket, "level": s.level })).collect::<Vec<_>>(),
                                           "dir": match p.desc { None => serde_json::Value::Null, Some(true) => "desc".into(), Some(false) => "asc".into() } })
                .as_object().cloned().map(|mut o| {
                    if p.collapse { o.insert("collapse".into(), true.into()); }
                    if let Some(g) = &p.sort {
                        o.insert("sort".into(), serde_json::json!({ "name": g.name, "dir": match g.desc { None => serde_json::Value::Null, Some(true) => "desc".into(), Some(false) => "asc".into() } }));
                    }
                    serde_json::Value::Object(o)
                }).unwrap(),
        }
    }

    fn entries_json(l: &[group::Entry]) -> serde_json::Value {
        serde_json::Value::Array(l.iter().map(|e| match e {
            group::Entry::Header { depth, id, label, count } => serde_json::json!(["h", depth, id, label, count]),
            group::Entry::Row(i) => serde_json::json!(["r", i]),
        }).collect())
    }

    #[test]
    fn group_vectors() {
        let t = vectors();
        let g = &t["group"];
        let known_s: Vec<String> = g["known"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
        let known: Vec<&str> = known_s.iter().map(String::as_str).collect();
        let aliases: Vec<(&str, &str)> = g["aliases"].as_object().unwrap().iter().map(|(k, v)| (k.as_str(), v.as_str().unwrap())).collect();
        let today = g["today"].as_str().unwrap();
        for c in g["parse"].as_array().unwrap() {
            assert_eq!(parsed_json(&group::parse_group(c["text"].as_str().unwrap(), &known, &aliases)), c["expect"], "parse {}", c["text"]);
        }
        for c in g["value"].as_array().unwrap() {
            let spec = group::Spec { name: String::new(), bucket: c["bucket"].as_str().unwrap().into(), level: c["level"].as_u64().unwrap() as usize };
            let (k, l) = group::group_value(&spec, c["raw"].as_str().unwrap(), today);
            assert_eq!(serde_json::json!([k, l]), c["expect"], "value {} {}", c["bucket"], c["raw"]);
        }
        let rows = g["rows"].as_array().unwrap();
        let get = |i: usize, n: &str| rows[i][n].as_str().unwrap_or("").to_string();
        for c in g["layout"].as_array().unwrap() {
            let p = group::parse_group(c["text"].as_str().unwrap(), &known, &aliases).unwrap();
            assert_eq!(entries_json(&group::group_layout(rows.len(), &p, &get, today, &|_, _| None)), c["expect"], "layout {}", c["text"]);
        }
        let v = &g["visible"];
        let lay = group::group_layout(rows.len(), &group::parse_group(v["text"].as_str().unwrap(), &known, &aliases).unwrap(), &get, today, &|_, _| None);
        for (col, want) in v["collapsed"].as_array().unwrap().iter().zip(v["expect"].as_array().unwrap()) {
            let set: std::collections::HashSet<String> = col.as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
            assert_eq!(&entries_json(&group::group_visible(&lay, &set)), want, "visible {col}");
        }
        for c in g["extract"].as_array().unwrap() {
            let toks: Vec<String> = c["tokens"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
            let (rest, p) = group::extract_group(&toks, &known, &aliases, &|_| false);
            assert_eq!(serde_json::json!([rest, parsed_json(&p)]), c["expect"], "extract {}", c["tokens"]);
        }
    }

    /// /g is position-independent and leaves every other token (filters, /s, a /clip or /face value, a //tag value)
    /// exactly as it was, so the server filters first and the grouping only ever sees the survivors.
    #[test]
    fn group_composes_with_the_pipeline() {
        let base = ["//name", "rvt", "/s/size/asc", "/g/dm/week", "plain"];
        let (want_rest, want_group) = extract_group_q(&base.join(" "));
        assert!(want_group.is_some());
        // every typing order of the four stages gives the same remaining query and the same grouping
        let idx: Vec<usize> = (0..base.len()).collect();
        fn perms(v: &[usize]) -> Vec<Vec<usize>> {
            if v.len() <= 1 { return vec![v.to_vec()]; }
            let mut out = Vec::new();
            for i in 0..v.len() {
                let mut rest = v.to_vec();
                let x = rest.remove(i);
                for mut p in perms(&rest) { p.insert(0, x); out.push(p); }
            }
            out
        }
        for p in perms(&idx) {
            let toks: Vec<&str> = p.iter().map(|i| base[*i]).collect();
            // `//name` owns the token after it, so only orders that keep the pair together are the same query
            let a = toks.iter().position(|t| *t == "//name").unwrap();
            if toks.get(a + 1) != Some(&"rvt") { continue; }
            let (rest, g) = extract_group_q(&toks.join(" "));
            assert_eq!(g, want_group, "grouping for {toks:?}");
            let mut r: Vec<&str> = rest.split(' ').collect();
            let mut w: Vec<&str> = want_rest.split(' ').collect();
            r.retain(|t| *t != "/s/size/asc"); w.retain(|t| *t != "/s/size/asc");
            let pair = |v: &[&str]| v.iter().position(|t| *t == "//name").map(|i| v.get(i + 1) == Some(&"rvt"));
            assert_eq!(pair(&r), Some(true), "//name still owns rvt in {toks:?}");
            r.sort(); w.sort();
            assert_eq!(r, w, "remaining query for {toks:?}");
        }
        // values owned by another command are never read as /g
        let (rest, g) = extract_group_q("/clip /g/dm brick");
        assert!(g.is_none() && rest == "/clip /g/dm brick", "/clip owns its value: {rest}");
        let (rest, g) = extract_group_q("//path /g/dm /g/pf");
        assert!(g.is_some() && rest == "//path /g/dm", "//path owns its value, the next /g stands: {rest}");
        // an inert /g is dropped and the query keeps working
        let (rest, g) = extract_group_q("rvt /g/nosuchtype");
        assert!(g.is_none() && rest == "rvt");
    }

    #[test]
    fn direction_words() {
        let t = vectors();
        for c in t["direction"].as_array().unwrap() {
            let got = sort_direction(c["word"].as_str().unwrap()).map(|d| if d { "desc" } else { "asc" });
            assert_eq!(got, c["expect"].as_str(), "word {}", c["word"]);
        }
    }
}

#[cfg(test)]
mod keys_token_tests {
    use super::query_terms;
    #[test]
    fn view_commands_keys_are_not_words() {
        // 2026-11-21: the keys (and a /s direction) after a bare /s or /g are not words to highlight
        assert_eq!(query_terms("brick /s size desc /g dm/week foo"), vec!["brick", "foo"]);
        assert_eq!(query_terms("/s size reddit"), vec!["reddit"]);
        assert_eq!(query_terms("/s/size /g/dm bar"), vec!["bar"]);
        assert_eq!(query_terms("//path /s x"), vec!["x"]); // the //path value is `/s`; `x` is a word
    }
}
