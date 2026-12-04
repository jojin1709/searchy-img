#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use axum::extract::{Query, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Json};
use axum::routing::{get, post};
use fastembed::{
    EmbeddingModel, ImageEmbedding, ImageEmbeddingModel, ImageInitOptions, TextEmbedding,
    TextInitOptions,
};
use ignore::WalkBuilder;
use image::imageops::FilterType;
use notify::{RecursiveMode, Watcher};
use ocrs::{ImageSource, OcrEngine, OcrEngineParams};
use rayon::prelude::*;
use rten::Model;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::window::{Icon, Theme, WindowBuilder};
use wry::{WebContext, WebViewBuilder};
use zerocopy::IntoBytes;

const MAX_IMAGE_DIM: u32 = 2400;
const COMMIT_BATCH_SIZE: usize = 50;
const CLIP_BATCH_SIZE: usize = 16;
const CLIP_DIM: usize = 512;
const RRF_K: f64 = 60.0;
const DEFAULT_PORT: u16 = 7878;
const WATCHER_DEBOUNCE_MS: u64 = 1500;
const DET_MODEL_NAME: &str = "text-detection.rten";
const REC_MODEL_NAME: &str = "text-recognition.rten";
const MODEL_BASE_URL: &str = "https://huggingface.co/robertknight/ocrs/resolve/main";
const INDEX_HTML: &str = include_str!("index.html");
const ICON_ICO: &[u8] = include_bytes!("../assets/icon.ico");
const LOGO_PNG: &[u8] = include_bytes!("../docs/assets/logo.png");
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

const SKIP_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    "target",
    "venv",
    ".venv",
    "__pycache__",
];

static VEC_EXT_INIT: Once = Once::new();

#[derive(Clone, Debug)]
struct CrawledFile {
    path: String,
    size: i64,
    mtime: i64,
}

#[derive(Clone, Debug)]
struct DbRow {
    size: i64,
    mtime: i64,
    hash: String,
    has_vec: bool,
}

struct HashResult {
    file: CrawledFile,
    hash: Result<String>,
}

struct OcrWorkItem {
    file: CrawledFile,
    hash: String,
}

struct OcrOutcome {
    file: CrawledFile,
    hash: String,
    result: Result<(String, i64)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchMode {
    Hybrid,
    Visual,
    Text,
}

#[derive(Serialize)]
struct SearchResult {
    path: String,
    filename: String,
    rrf_score: f64,
    ocr_rank: Option<usize>,
    visual_rank: Option<usize>,
    snippet: Option<String>,
}

struct IndexStats {
    images_found: usize,
    unchanged: usize,
    touched: usize,
    reused: usize,
    ocred: usize,
    failed: usize,
    clip_done: usize,
    clip_failed: usize,
    unreadable: usize,
    pruned: usize,
    workers: usize,
    crawl_elapsed: Duration,
    diff_elapsed: Duration,
    ocr_elapsed: Duration,
    clip_elapsed: Duration,
    total_elapsed: Duration,
}

#[derive(Clone, Serialize, Deserialize)]
struct AppConfig {
    folders: Vec<String>,
    theme: String,
}

#[derive(Clone, Serialize)]
struct ServerStatus {
    phase: String,
    message: String,
    done: usize,
    total: usize,
    percent: u8,
    rate: f64,
    indexed_count: usize,
}

enum WorkerCmd {
    SyncNow,
    ReloadFolders(Vec<PathBuf>),
}

struct AppState {
    db: Arc<Mutex<Connection>>,
    text_model: Arc<Mutex<Option<TextEmbedding>>>,
    status: Arc<Mutex<ServerStatus>>,
    config: Arc<Mutex<AppConfig>>,
    worker_tx: mpsc::Sender<WorkerCmd>,
}

thread_local! {
    static THREAD_ENGINE: OnceCell<Result<OcrEngine, String>> = const { OnceCell::new() };
}

#[cfg(windows)]
fn attach_parent_console() {
    const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
    unsafe extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
    }
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn default_screenshots_folder() -> Result<PathBuf> {
    let userprofile = env::var("USERPROFILE").context("USERPROFILE environment variable not set")?;
    let base = PathBuf::from(userprofile);
    let onedrive = base.join("OneDrive").join("Pictures").join("Screenshots");
    if onedrive.is_dir() {
        return Ok(onedrive);
    }
    let standard = base.join("Pictures").join("Screenshots");
    if standard.is_dir() {
        return Ok(standard);
    }
    let pictures = base.join("Pictures");
    if pictures.is_dir() {
        return Ok(pictures);
    }
    Ok(base)
}

fn open_url_in_browser(url: &str) {
    let _ = Command::new("explorer.exe").arg(url).spawn();
}

fn main() -> Result<()> {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        let folder = default_screenshots_folder()?;
        return cmd_gui(&folder, DEFAULT_PORT);
    }

    #[cfg(windows)]
    attach_parent_console();

    match args[1].as_str() {
        "index" => {
            if args.len() < 3 {
                eprintln!("Usage: snaprecall index <folder>");
                std::process::exit(1);
            }
            let folder = PathBuf::from(&args[2]);
            cmd_index(&folder)
        }
        "search" => {
            if args.len() < 3 {
                eprintln!("Usage: snaprecall search <words> [--mode hybrid|visual|text]");
                std::process::exit(1);
            }
            let (query, mode) = parse_search_args(&args[2..])?;
            cmd_search(&query, mode)
        }
        "serve" => {
            let (folder, port) = if args.len() < 3 {
                (default_screenshots_folder()?, DEFAULT_PORT)
            } else {
                parse_serve_args(&args[2..])?
            };
            cmd_serve(&folder, port, false)
        }
        "gui" => {
            let (folder, port) = if args.len() < 3 {
                (default_screenshots_folder()?, DEFAULT_PORT)
            } else {
                parse_serve_args(&args[2..])?
            };
            cmd_gui(&folder, port)
        }
        _ => {
            print_usage();
            std::process::exit(1);
        }
    }
}

fn print_usage() {
    eprintln!("Usage:");
    eprintln!("  snaprecall              (launch native SnapRecall desktop app)");
    eprintln!("  snaprecall index <folder>");
    eprintln!("  snaprecall search <words> [--mode hybrid|visual|text]");
    eprintln!("  snaprecall serve [folder] [--port 7878]");
}

fn parse_search_mode(val: &str) -> Result<SearchMode> {
    match val.to_ascii_lowercase().as_str() {
        "hybrid" => Ok(SearchMode::Hybrid),
        "visual" => Ok(SearchMode::Visual),
        "text" => Ok(SearchMode::Text),
        other => bail!("Unknown search mode '{other}'. Expected hybrid, visual, or text"),
    }
}

fn parse_search_args(args: &[String]) -> Result<(String, SearchMode)> {
    let mut mode = SearchMode::Hybrid;
    let mut words = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--mode" {
            i += 1;
            if i >= args.len() {
                bail!("--mode requires a value: hybrid, visual, or text");
            }
            mode = parse_search_mode(&args[i])?;
        } else if let Some(val) = args[i].strip_prefix("--mode=") {
            mode = parse_search_mode(val)?;
        } else {
            words.push(args[i].as_str());
        }
        i += 1;
    }

    let query = words.join(" ").trim().to_string();
    if query.is_empty() {
        bail!("Search query cannot be empty");
    }
    Ok((query, mode))
}

fn parse_serve_args(args: &[String]) -> Result<(PathBuf, u16)> {
    let mut folder: Option<PathBuf> = None;
    let mut port = DEFAULT_PORT;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--port" {
            i += 1;
            if i >= args.len() {
                bail!("--port requires a port number");
            }
            port = args[i].parse::<u16>().context("Invalid port number")?;
        } else if let Some(val) = args[i].strip_prefix("--port=") {
            port = val.parse::<u16>().context("Invalid port number")?;
        } else if folder.is_none() {
            folder = Some(PathBuf::from(&args[i]));
        } else {
            bail!("Unexpected argument: {}", args[i]);
        }
        i += 1;
    }
    let folder = folder.context("Missing <folder> argument for serve")?;
    Ok((folder, port))
}

fn app_data_dir() -> Option<PathBuf> {
    env::var("LOCALAPPDATA")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|base| PathBuf::from(base).join("SnapRecall"))
}

fn db_path() -> PathBuf {
    if let Ok(val) = env::var("SNAPRECALL_DB").or_else(|_| env::var("SEARCHY_DB"))
        && !val.trim().is_empty()
    {
        return PathBuf::from(val);
    }

    let local_db = PathBuf::from("snaprecall.db");
    if local_db.exists() {
        return local_db;
    }

    let in_repo = Path::new("Cargo.toml").exists();
    let cwd_writable = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(".snaprecall_write_probe")
        .map(|_| {
            let _ = std::fs::remove_file(".snaprecall_write_probe");
            true
        })
        .unwrap_or(false);

    if in_repo && cwd_writable {
        return local_db;
    }

    if let Some(dir) = app_data_dir() {
        let _ = std::fs::create_dir_all(&dir);
        return dir.join("snaprecall.db");
    }

    local_db
}

fn fastembed_cache_dir() -> PathBuf {
    if let Ok(val) = env::var("HF_HOME")
        && !val.trim().is_empty()
    {
        return PathBuf::from(val);
    }
    if let Ok(val) = env::var("FASTEMBED_CACHE_DIR")
        && !val.trim().is_empty()
    {
        return PathBuf::from(val);
    }
    let local_cache = PathBuf::from(".fastembed_cache");
    if local_cache.exists() || Path::new("Cargo.toml").exists() {
        return local_cache;
    }
    if let Some(dir) = app_data_dir() {
        let cache = dir.join("fastembed_cache");
        let _ = std::fs::create_dir_all(&cache);
        return cache;
    }
    local_cache
}

fn register_sqlite_vec() {
    VEC_EXT_INIT.call_once(|| unsafe {
        #[allow(clippy::missing_transmute_annotations)]
        rusqlite::ffi::sqlite3_auto_extension(Some(std::mem::transmute(
            sqlite_vec::sqlite3_vec_init as *const (),
        )));
    });
}

fn open_db() -> Result<Connection> {
    register_sqlite_vec();
    let path = db_path();
    let conn = Connection::open(&path)
        .with_context(|| format!("Failed to open SQLite DB at {}", path.display()))?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         CREATE TABLE IF NOT EXISTS images (
             path TEXT PRIMARY KEY,
             size INTEGER NOT NULL,
             mtime INTEGER NOT NULL,
             hash TEXT NOT NULL,
             ocr_text TEXT NOT NULL,
             ocr_ms INTEGER NOT NULL,
             indexed_at INTEGER NOT NULL,
             has_vec INTEGER NOT NULL DEFAULT 0
         );
         CREATE INDEX IF NOT EXISTS idx_images_hash ON images(hash);
         CREATE VIRTUAL TABLE IF NOT EXISTS images_fts USING fts5(path UNINDEXED, text);
         CREATE VIRTUAL TABLE IF NOT EXISTS images_vec USING vec0(
             path TEXT PRIMARY KEY,
             embedding float[512]
         );",
    )?;

    let mut has_vec_col = false;
    {
        let mut stmt = conn.prepare("PRAGMA table_info(images)")?;
        let cols = stmt.query_map([], |row| row.get::<_, String>(1))?;
        for col in cols {
            if col? == "has_vec" {
                has_vec_col = true;
                break;
            }
        }
    }
    if !has_vec_col {
        conn.execute(
            "ALTER TABLE images ADD COLUMN has_vec INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }

    Ok(conn)
}

fn normalize_path(path: &Path) -> Result<String> {
    let canon = std::fs::canonicalize(path)
        .with_context(|| format!("Failed to canonicalize path: {}", path.display()))?;
    let s = canon.to_string_lossy();
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    Ok(stripped.to_string())
}

fn is_supported_image(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "bmp"
    )
}

fn is_skipped_dir(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    SKIP_DIRS.iter().any(|&skip| name.eq_ignore_ascii_case(skip))
}

fn mtime_ms(meta: &std::fs::Metadata) -> Result<i64> {
    let modified = meta.modified()?;
    let dur = modified.duration_since(UNIX_EPOCH).unwrap_or_default();
    Ok(dur.as_millis() as i64)
}

fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn resolve_models_dir() -> PathBuf {
    if let Ok(val) = env::var("OCRS_MODELS")
        && !val.trim().is_empty()
    {
        return PathBuf::from(val);
    }

    let cwd_models = PathBuf::from("models");
    if cwd_models.join(DET_MODEL_NAME).is_file() && cwd_models.join(REC_MODEL_NAME).is_file() {
        return cwd_models;
    }

    if let Ok(exe) = env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        let exe_models = exe_dir.join("models");
        if exe_models.join(DET_MODEL_NAME).is_file() && exe_models.join(REC_MODEL_NAME).is_file() {
            return exe_models;
        }
    }

    cwd_models
}

fn check_models() -> Result<(PathBuf, PathBuf)> {
    let dir = resolve_models_dir();
    let det = dir.join(DET_MODEL_NAME);
    let rec = dir.join(REC_MODEL_NAME);

    if !det.is_file() || !rec.is_file() {
        eprintln!(
            "Missing OCR model(s) in '{}'. Download them with:",
            dir.display()
        );
        eprintln!(
            "  curl.exe -L --create-dirs -o \"{}\" \"{}/text-detection-ssfbcj81.rten\"",
            det.display(),
            MODEL_BASE_URL
        );
        eprintln!(
            "  curl.exe -L --create-dirs -o \"{}\" \"{}/text-rec-checkpoint-s52qdbqt.rten\"",
            rec.display(),
            MODEL_BASE_URL
        );
        std::process::exit(1);
    }
    Ok((det, rec))
}

fn worker_count() -> usize {
    env::var("SEARCHY_WORKERS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(2)
}

fn crawl_folder(root: &Path) -> Result<(Vec<CrawledFile>, usize)> {
    let (tx, rx) = mpsc::channel::<Result<CrawledFile, ()>>();

    let walker = WalkBuilder::new(root)
        .standard_filters(false)
        .filter_entry(|entry| {
            if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                return !is_skipped_dir(entry.path());
            }
            true
        })
        .build_parallel();

    walker.run(|| {
        let tx = tx.clone();
        Box::new(move |entry| {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => {
                    let _ = tx.send(Err(()));
                    return ignore::WalkState::Continue;
                }
            };

            let is_file = entry.file_type().map(|ft| ft.is_file()).unwrap_or(false);
            if !is_file || !is_supported_image(entry.path()) {
                return ignore::WalkState::Continue;
            }

            let item = (|| -> Result<CrawledFile> {
                let norm = normalize_path(entry.path())?;
                let meta = entry.metadata()?;
                let size = meta.len() as i64;
                let mtime = mtime_ms(&meta)?;
                Ok(CrawledFile {
                    path: norm,
                    size,
                    mtime,
                })
            })();

            match item {
                Ok(f) => {
                    let _ = tx.send(Ok(f));
                }
                Err(_) => {
                    let _ = tx.send(Err(()));
                }
            }

            ignore::WalkState::Continue
        })
    });

    drop(tx);

    let mut files = Vec::new();
    let mut unreadable = 0usize;
    for msg in rx {
        match msg {
            Ok(f) => files.push(f),
            Err(()) => unreadable += 1,
        }
    }

    Ok((files, unreadable))
}

fn hash_file(path: &str) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("Failed to open {path}"))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn is_under_root(path: &str, root: &str) -> bool {
    if path == root {
        return true;
    }
    let root_trimmed = root.trim_end_matches(['\\', '/']);
    if path.len() <= root_trimmed.len() {
        return false;
    }
    if !path.starts_with(root_trimmed) {
        return false;
    }
    matches!(
        path.as_bytes().get(root_trimmed.len()),
        Some(b'\\') | Some(b'/')
    )
}

fn save_image_and_fts(
    tx: &rusqlite::Transaction<'_>,
    file: &CrawledFile,
    hash: &str,
    ocr_text: &str,
    ocr_ms: i64,
    indexed_at: i64,
    has_vec: bool,
) -> Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO images (path, size, mtime, hash, ocr_text, ocr_ms, indexed_at, has_vec)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            file.path,
            file.size,
            file.mtime,
            hash,
            ocr_text,
            ocr_ms,
            indexed_at,
            has_vec as i64
        ],
    )?;
    tx.execute(
        "DELETE FROM images_fts WHERE path = ?1",
        params![file.path],
    )?;
    tx.execute(
        "INSERT INTO images_fts (path, text) VALUES (?1, ?2)",
        params![file.path, ocr_text],
    )?;
    Ok(())
}

fn save_vec_bytes(tx: &rusqlite::Transaction<'_>, path: &str, vec_bytes: &[u8]) -> Result<()> {
    tx.execute("DELETE FROM images_vec WHERE path = ?1", params![path])?;
    tx.execute(
        "INSERT INTO images_vec (path, embedding) VALUES (?1, ?2)",
        params![path, vec_bytes],
    )?;
    tx.execute(
        "UPDATE images SET has_vec = 1 WHERE path = ?1",
        params![path],
    )?;
    Ok(())
}

fn run_ocr_with_engine(engine: &OcrEngine, path: &str) -> Result<(String, i64)> {
    let t0 = Instant::now();
    let mut img = image::open(path).with_context(|| format!("Failed to decode image {path}"))?;
    let (w, h) = (img.width(), img.height());
    if w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
        img = img.resize(MAX_IMAGE_DIM, MAX_IMAGE_DIM, FilterType::Triangle);
    }
    let rgb = img.into_rgb8();
    let source = ImageSource::from_bytes(rgb.as_raw(), rgb.dimensions())
        .map_err(|e| anyhow::anyhow!("ImageSource error: {e:?}"))?;
    let input = engine
        .prepare_input(source)
        .map_err(|e| anyhow::anyhow!("OCR prepare_input error: {e}"))?;
    let text = engine
        .get_text(&input)
        .map_err(|e| anyhow::anyhow!("OCR get_text error: {e}"))?;
    let elapsed_ms = t0.elapsed().as_millis() as i64;
    Ok((text, elapsed_ms))
}

fn new_clip_image_model() -> Result<ImageEmbedding> {
    ImageEmbedding::try_new(
        ImageInitOptions::new(ImageEmbeddingModel::ClipVitB32)
            .with_cache_dir(fastembed_cache_dir())
            .with_show_download_progress(true),
    )
    .context("Failed to initialize CLIP ImageEmbedding model")
}

fn new_clip_text_model() -> Result<TextEmbedding> {
    TextEmbedding::try_new(
        TextInitOptions::new(EmbeddingModel::ClipVitB32)
            .with_cache_dir(fastembed_cache_dir())
            .with_show_download_progress(true),
    )
    .context("Failed to initialize CLIP TextEmbedding model")
}

fn config_path() -> PathBuf {
    let local_cfg = PathBuf::from("snaprecall.config.json");
    if local_cfg.exists() || Path::new("Cargo.toml").exists() {
        return local_cfg;
    }
    if let Some(dir) = app_data_dir() {
        let _ = std::fs::create_dir_all(&dir);
        return dir.join("snaprecall.config.json");
    }
    local_cfg
}

fn load_config(default_folder: &Path) -> AppConfig {
    let path = config_path();
    if let Ok(bytes) = std::fs::read(&path)
        && let Ok(cfg) = serde_json::from_slice::<AppConfig>(&bytes)
    {
        return cfg;
    }
    let norm = normalize_path(default_folder)
        .unwrap_or_else(|_| default_folder.to_string_lossy().to_string());
    let cfg = AppConfig {
        folders: vec![norm],
        theme: "light".to_string(),
    };
    let _ = save_config(&cfg);
    cfg
}

fn save_config(cfg: &AppConfig) -> Result<()> {
    let path = config_path();
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    let json = serde_json::to_string_pretty(cfg)?;
    std::fs::write(&path, json)?;
    Ok(())
}

fn index_folder_with_db(
    folder: &Path,
    db: &Mutex<Connection>,
    img_model_opt: Option<&mut ImageEmbedding>,
    show_progress: bool,
    status_opt: Option<&Arc<Mutex<ServerStatus>>>,
) -> Result<IndexStats> {
    let total_t0 = Instant::now();

    if !folder.exists() {
        bail!("Folder does not exist: {}", folder.display());
    }
    let root_norm = normalize_path(folder)?;
    let (det_model_path, rec_model_path) = check_models()?;
    let workers = worker_count();

    // 1. Crawl
    let crawl_t0 = Instant::now();
    let (crawled_files, mut unreadable) = crawl_folder(folder)?;
    let crawl_elapsed = crawl_t0.elapsed();
    let images_found = crawled_files.len();

    // 2. Load existing DB rows (short lock)
    let diff_t0 = Instant::now();
    let mut existing: HashMap<String, DbRow> = HashMap::new();
    {
        let conn = db.lock().unwrap();
        let mut stmt = conn.prepare("SELECT path, size, mtime, hash, has_vec FROM images")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                DbRow {
                    size: row.get(1)?,
                    mtime: row.get(2)?,
                    hash: row.get(3)?,
                    has_vec: row.get::<_, i64>(4)? != 0,
                },
            ))
        })?;
        for r in rows {
            let (p, db_row) = r?;
            existing.insert(p, db_row);
        }
    }

    let crawled_paths: HashSet<String> = crawled_files.iter().map(|f| f.path.clone()).collect();

    // 3. Check unchanged (size + mtime match)
    let mut unchanged = 0usize;
    let mut to_hash: Vec<CrawledFile> = Vec::new();
    let mut clip_queue: Vec<String> = Vec::new();

    for f in crawled_files {
        if let Some(row) = existing.get(&f.path)
            && row.size == f.size
            && row.mtime == f.mtime
        {
            unchanged += 1;
            if !row.has_vec {
                clip_queue.push(f.path);
            }
            continue;
        }
        to_hash.push(f);
    }

    // 4. Parallel blake3 hashing (no DB lock held)
    let hash_results: Vec<HashResult> = to_hash
        .into_par_iter()
        .map(|file| {
            let hash = hash_file(&file.path);
            HashResult { file, hash }
        })
        .collect();

    // Decide & write touches/reuses/prunes under short DB lock
    let mut touched = 0usize;
    let mut reused = 0usize;
    let mut pruned = 0usize;
    let mut ocr_queue: Vec<OcrWorkItem> = Vec::new();

    {
        let mut conn = db.lock().unwrap();
        {
            let db_tx = conn.transaction()?;
            let mut touch_stmt =
                db_tx.prepare("UPDATE images SET size = ?1, mtime = ?2 WHERE path = ?3")?;
            let mut find_hash_stmt =
                db_tx.prepare("SELECT ocr_text FROM images WHERE hash = ?1 LIMIT 1")?;
            let mut find_vec_stmt = db_tx.prepare(
                "SELECT v.embedding FROM images_vec v
                 JOIN images i ON i.path = v.path
                 WHERE i.hash = ?1 LIMIT 1",
            )?;

            let now = now_epoch_secs();
            for res in hash_results {
                let hash = match res.hash {
                    Ok(h) => h,
                    Err(_) => {
                        unreadable += 1;
                        continue;
                    }
                };

                if let Some(row) = existing.get(&res.file.path)
                    && row.hash == hash
                {
                    touch_stmt.execute(params![res.file.size, res.file.mtime, res.file.path])?;
                    touched += 1;
                    if !row.has_vec {
                        clip_queue.push(res.file.path);
                    }
                    continue;
                }

                let existing_ocr: Option<String> = find_hash_stmt
                    .query_row(params![hash], |row| row.get(0))
                    .optional()?;

                if let Some(ocr_text) = existing_ocr {
                    let existing_vec: Option<Vec<u8>> = find_vec_stmt
                        .query_row(params![hash], |row| row.get(0))
                        .optional()?;
                    let has_vec = existing_vec.is_some();
                    save_image_and_fts(&db_tx, &res.file, &hash, &ocr_text, 0, now, has_vec)?;
                    if let Some(vec_bytes) = existing_vec {
                        save_vec_bytes(&db_tx, &res.file.path, &vec_bytes)?;
                    } else {
                        clip_queue.push(res.file.path.clone());
                    }
                    reused += 1;
                } else {
                    ocr_queue.push(OcrWorkItem {
                        file: res.file,
                        hash,
                    });
                }
            }
            drop(touch_stmt);
            drop(find_hash_stmt);
            drop(find_vec_stmt);
            db_tx.commit()?;
        }

        // 5. Prune deleted files under scanned root
        {
            let db_tx = conn.transaction()?;
            let mut del_img = db_tx.prepare("DELETE FROM images WHERE path = ?1")?;
            let mut del_fts = db_tx.prepare("DELETE FROM images_fts WHERE path = ?1")?;
            let mut del_vec = db_tx.prepare("DELETE FROM images_vec WHERE path = ?1")?;
            for path in existing.keys() {
                if is_under_root(path, &root_norm) && !crawled_paths.contains(path) {
                    del_img.execute(params![path])?;
                    del_fts.execute(params![path])?;
                    del_vec.execute(params![path])?;
                    pruned += 1;
                }
            }
            drop(del_img);
            drop(del_fts);
            drop(del_vec);
            db_tx.commit()?;
        }
    }
    let diff_elapsed = diff_t0.elapsed();

    // 6. OCR + storage (lock DB only when committing batches)
    let ocr_t0 = Instant::now();
    let total_ocr = ocr_queue.len();
    let mut ocred = 0usize;
    let mut failed = 0usize;

    if total_ocr > 0 {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .context("Failed to build rayon OCR thread pool")?;

        let (tx, rx) = mpsc::channel::<OcrOutcome>();
        let det_path = det_model_path.clone();
        let rec_path = rec_model_path.clone();

        std::thread::scope(|s| -> Result<()> {
            s.spawn(move || {
                let next_idx = AtomicUsize::new(0);
                pool.scope(|pool_s| {
                    for _ in 0..workers {
                        let tx = tx.clone();
                        let det_path = &det_path;
                        let rec_path = &rec_path;
                        let ocr_queue = &ocr_queue;
                        let next_idx = &next_idx;
                        pool_s.spawn(move |_| {
                            loop {
                                let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                                if idx >= ocr_queue.len() {
                                    break;
                                }
                                let item = &ocr_queue[idx];
                                let outcome = THREAD_ENGINE.with(|cell| {
                                    let engine_res = cell.get_or_init(|| {
                                        let det = Model::load_file(det_path).map_err(|e| {
                                            format!("Failed to load detection model: {e}")
                                        })?;
                                        let rec = Model::load_file(rec_path).map_err(|e| {
                                            format!("Failed to load recognition model: {e}")
                                        })?;
                                        OcrEngine::new(OcrEngineParams {
                                            detection_model: Some(det),
                                            recognition_model: Some(rec),
                                            ..Default::default()
                                        })
                                        .map_err(|e| format!("Failed to initialize OcrEngine: {e}"))
                                    });

                                    match engine_res {
                                        Ok(engine) => run_ocr_with_engine(engine, &item.file.path),
                                        Err(msg) => Err(anyhow::anyhow!("{msg}")),
                                    }
                                });

                                let _ = tx.send(OcrOutcome {
                                    file: item.file.clone(),
                                    hash: item.hash.clone(),
                                    result: outcome,
                                });
                            }
                        });
                    }
                });
                drop(tx);
            });

            let mut done = 0usize;
            let mut batch: Vec<(CrawledFile, String, String, i64)> = Vec::new();

            for outcome in rx {
                done += 1;
                match outcome.result {
                    Ok((text, ocr_ms)) => {
                        clip_queue.push(outcome.file.path.clone());
                        batch.push((outcome.file, outcome.hash, text, ocr_ms));
                        ocred += 1;

                        if batch.len() >= COMMIT_BATCH_SIZE {
                            let mut conn = db.lock().unwrap();
                            let db_tx = conn.transaction()?;
                            let now = now_epoch_secs();
                            for (f, h, t, ms) in batch.drain(..) {
                                save_image_and_fts(&db_tx, &f, &h, &t, ms, now, false)?;
                            }
                            db_tx.commit()?;
                        }
                    }
                    Err(err) => {
                        failed += 1;
                        if failed <= 5 {
                            eprintln!("\nOCR error [{}]: {err:#}", outcome.file.path);
                        }
                    }
                }

                let elapsed_s = ocr_t0.elapsed().as_secs_f64().max(0.001);
                let rate = done as f64 / elapsed_s;
                if let Some(st_lock) = status_opt {
                    let pct = ((done * 100) / total_ocr.max(1)).min(100) as u8;
                    let mut st = st_lock.lock().unwrap();
                    st.phase = "ocr".to_string();
                    st.message = format!("Reading text (OCR) from screenshots...");
                    st.done = done;
                    st.total = total_ocr;
                    st.percent = pct;
                    st.rate = rate;
                }
                if show_progress {
                    print!("\rOCR {done}/{total_ocr} ({rate:.2} img/s)   ");
                    let _ = io::stdout().flush();
                }
            }

            if !batch.is_empty() {
                let mut conn = db.lock().unwrap();
                let db_tx = conn.transaction()?;
                let now = now_epoch_secs();
                for (f, h, t, ms) in batch.drain(..) {
                    save_image_and_fts(&db_tx, &f, &h, &t, ms, now, false)?;
                }
                db_tx.commit()?;
            }
            if show_progress {
                println!();
            }
            Ok(())
        })?;
    }
    let ocr_elapsed = ocr_t0.elapsed();

    // 7. CLIP embeddings + sqlite-vec storage
    let clip_t0 = Instant::now();
    let total_clip = clip_queue.len();
    let mut clip_done = 0usize;
    let mut clip_failed = 0usize;

    if total_clip > 0 {
        let mut owned_model = if img_model_opt.is_none() {
            Some(new_clip_image_model()?)
        } else {
            None
        };
        let img_model = img_model_opt.unwrap_or_else(|| owned_model.as_mut().unwrap());

        let mut pending_vecs: Vec<(String, Vec<u8>)> = Vec::new();
        let mut processed = 0usize;

        for batch in clip_queue.chunks(CLIP_BATCH_SIZE) {
            match img_model.embed(batch, Some(CLIP_BATCH_SIZE)) {
                Ok(embeddings) => {
                    for (path, emb) in batch.iter().zip(embeddings.iter()) {
                        if emb.len() != CLIP_DIM {
                            clip_failed += 1;
                            continue;
                        }
                        pending_vecs.push((path.clone(), emb.as_slice().as_bytes().to_vec()));
                        clip_done += 1;
                    }
                }
                Err(batch_err) => {
                    for path in batch {
                        match img_model.embed(&[path.as_str()], Some(1)) {
                            Ok(embs) if embs.len() == 1 && embs[0].len() == CLIP_DIM => {
                                pending_vecs
                                    .push((path.clone(), embs[0].as_slice().as_bytes().to_vec()));
                                clip_done += 1;
                            }
                            Ok(_) | Err(_) => {
                                clip_failed += 1;
                                if clip_failed <= 5 {
                                    eprintln!("\nCLIP error [{path}]: {batch_err:#}");
                                }
                            }
                        }
                    }
                }
            }

            if pending_vecs.len() >= COMMIT_BATCH_SIZE {
                let mut conn = db.lock().unwrap();
                let db_tx = conn.transaction()?;
                for (p, bytes) in pending_vecs.drain(..) {
                    save_vec_bytes(&db_tx, &p, &bytes)?;
                }
                db_tx.commit()?;
            }

            processed += batch.len();
            let elapsed_s = clip_t0.elapsed().as_secs_f64().max(0.001);
            let rate = processed as f64 / elapsed_s;
            if let Some(st_lock) = status_opt {
                let pct = ((processed * 100) / total_clip.max(1)).min(100) as u8;
                let mut st = st_lock.lock().unwrap();
                st.phase = "clip".to_string();
                st.message = "Generating CLIP visual embeddings...".to_string();
                st.done = processed;
                st.total = total_clip;
                st.percent = pct;
                st.rate = rate;
            }
            if show_progress {
                print!("\rCLIP {processed}/{total_clip} ({rate:.2} img/s)   ");
                let _ = io::stdout().flush();
            }
        }

        if !pending_vecs.is_empty() {
            let mut conn = db.lock().unwrap();
            let db_tx = conn.transaction()?;
            for (p, bytes) in pending_vecs.drain(..) {
                save_vec_bytes(&db_tx, &p, &bytes)?;
            }
            db_tx.commit()?;
        }
        if show_progress {
            println!();
        }
    }
    let clip_elapsed = clip_t0.elapsed();
    let total_elapsed = total_t0.elapsed();

    Ok(IndexStats {
        images_found,
        unchanged,
        touched,
        reused,
        ocred,
        failed,
        clip_done,
        clip_failed,
        unreadable,
        pruned,
        workers,
        crawl_elapsed,
        diff_elapsed,
        ocr_elapsed,
        clip_elapsed,
        total_elapsed,
    })
}

fn print_index_summary(stats: &IndexStats) {
    println!(
        "images found: {} | unchanged: {} | touched: {} | reused: {} | OCR'd: {} ({} failed) | CLIP'd: {} ({} failed) | unreadable: {} | pruned: {}",
        stats.images_found,
        stats.unchanged,
        stats.touched,
        stats.reused,
        stats.ocred,
        stats.failed,
        stats.clip_done,
        stats.clip_failed,
        stats.unreadable,
        stats.pruned
    );
    println!(
        "crawl time: {:.2?} | hash+diff time: {:.2?} | ocr time ({} workers): {:.2?} | clip time: {:.2?} | total time: {:.2?}",
        stats.crawl_elapsed,
        stats.diff_elapsed,
        stats.workers,
        stats.ocr_elapsed,
        stats.clip_elapsed,
        stats.total_elapsed
    );
}

fn cmd_index(folder: &Path) -> Result<()> {
    let conn = open_db()?;
    let db = Mutex::new(conn);
    let stats = index_folder_with_db(folder, &db, None, true, None)?;
    print_index_summary(&stats);
    Ok(())
}

fn build_fts_prefix_query(input: &str) -> Option<String> {
    let terms: Vec<String> = input
        .split_whitespace()
        .filter(|t| !t.is_empty())
        .map(|t| {
            let escaped = t.replace('"', "\"\"");
            format!("\"{escaped}\"*")
        })
        .collect();

    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" "))
    }
}

struct FtsHit {
    path: String,
    rank: usize,
    snippet: String,
}

struct VecHit {
    path: String,
    rank: usize,
}

fn query_fts(conn: &Connection, words: &str, limit: usize) -> Result<Vec<FtsHit>> {
    let Some(fts_query) = build_fts_prefix_query(words) else {
        return Ok(Vec::new());
    };
    let mut stmt = conn.prepare(
        "SELECT path, snippet(images_fts, 1, '[', ']', '...', 16)
         FROM images_fts
         WHERE images_fts MATCH ?1
         ORDER BY rank
         LIMIT ?2",
    )?;
    let mut rows = stmt.query(params![fts_query, limit as i64])?;
    let mut hits = Vec::new();
    let mut rank = 1usize;
    while let Some(row) = rows.next()? {
        let path: String = row.get(0)?;
        let raw_snippet: String = row.get(1)?;
        let snippet = raw_snippet.split_whitespace().collect::<Vec<_>>().join(" ");
        hits.push(FtsHit {
            path,
            rank,
            snippet,
        });
        rank += 1;
    }
    Ok(hits)
}

fn query_vec(
    conn: &Connection,
    text_model: &mut TextEmbedding,
    query: &str,
    k: usize,
) -> Result<Vec<VecHit>> {
    let embs = text_model
        .embed(vec![query], None)
        .context("Failed to embed search query")?;
    let emb = embs
        .into_iter()
        .next()
        .context("CLIP TextEmbedding returned empty result")?;
    if emb.len() != CLIP_DIM {
        bail!("Expected {CLIP_DIM}-dim query embedding, got {}", emb.len());
    }

    let mut stmt = conn.prepare(
        "SELECT path, distance
         FROM images_vec
         WHERE embedding MATCH ?1 AND k = ?2
         ORDER BY distance",
    )?;
    let mut rows = stmt.query(params![emb.as_slice().as_bytes(), k as i64])?;
    let mut hits = Vec::new();
    let mut rank = 1usize;
    while let Some(row) = rows.next()? {
        let path: String = row.get(0)?;
        hits.push(VecHit { path, rank });
        rank += 1;
    }
    Ok(hits)
}

fn run_hybrid_search(
    db: &Mutex<Connection>,
    text_model: Option<&Mutex<TextEmbedding>>,
    words: &str,
    mode: SearchMode,
    limit: usize,
) -> Result<Vec<SearchResult>> {
    let vec_hits = match mode {
        SearchMode::Hybrid | SearchMode::Visual => {
            // Embed query BEFORE locking DB
            let query_emb = if let Some(m_lock) = text_model {
                let mut m = m_lock.lock().unwrap();
                let embs = m
                    .embed(vec![words], None)
                    .context("Failed to embed search query")?;
                embs.into_iter()
                    .next()
                    .context("CLIP TextEmbedding returned empty result")?
            } else {
                let mut m = new_clip_text_model()?;
                let embs = m
                    .embed(vec![words], None)
                    .context("Failed to embed search query")?;
                embs.into_iter()
                    .next()
                    .context("CLIP TextEmbedding returned empty result")?
            };
            if query_emb.len() != CLIP_DIM {
                bail!(
                    "Expected {CLIP_DIM}-dim query embedding, got {}",
                    query_emb.len()
                );
            }

            let conn = db.lock().unwrap();
            let mut stmt = conn.prepare(
                "SELECT path, distance
                 FROM images_vec
                 WHERE embedding MATCH ?1 AND k = ?2
                 ORDER BY distance",
            )?;
            let mut rows = stmt.query(params![query_emb.as_slice().as_bytes(), 30i64])?;
            let mut hits = Vec::new();
            let mut rank = 1usize;
            while let Some(row) = rows.next()? {
                hits.push(VecHit {
                    path: row.get(0)?,
                    rank,
                });
                rank += 1;
            }
            hits
        }
        SearchMode::Text => Vec::new(),
    };

    let fts_hits = match mode {
        SearchMode::Hybrid | SearchMode::Text => {
            let conn = db.lock().unwrap();
            query_fts(&conn, words, 30)?
        }
        SearchMode::Visual => Vec::new(),
    };

    let mut by_path: HashMap<String, SearchResult> = HashMap::new();
    for hit in fts_hits {
        let rrf = 1.0 / (RRF_K + hit.rank as f64);
        let filename = Path::new(&hit.path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&hit.path)
            .to_string();
        let entry = by_path.entry(hit.path.clone()).or_insert(SearchResult {
            path: hit.path,
            filename,
            rrf_score: 0.0,
            ocr_rank: None,
            visual_rank: None,
            snippet: None,
        });
        entry.rrf_score += rrf;
        entry.ocr_rank = Some(hit.rank);
        entry.snippet = Some(hit.snippet);
    }

    for hit in vec_hits {
        let rrf = 1.0 / (RRF_K + hit.rank as f64);
        let filename = Path::new(&hit.path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&hit.path)
            .to_string();
        let entry = by_path.entry(hit.path.clone()).or_insert(SearchResult {
            path: hit.path,
            filename,
            rrf_score: 0.0,
            ocr_rank: None,
            visual_rank: None,
            snippet: None,
        });
        entry.rrf_score += rrf;
        entry.visual_rank = Some(hit.rank);
    }

    let mut results: Vec<SearchResult> = by_path.into_values().collect();
    results.sort_by(|a, b| {
        b.rrf_score
            .partial_cmp(&a.rrf_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.path.cmp(&b.path))
    });
    results.truncate(limit);
    Ok(results)
}

fn cmd_search(words: &str, mode: SearchMode) -> Result<()> {
    let t0 = Instant::now();
    let conn = open_db()?;
    let db = Mutex::new(conn);

    // Keep unused helper quiet if needed; query_vec is still useful for standalone callers
    let _ = query_vec;

    let results = run_hybrid_search(&db, None, words, mode, 15)?;

    if results.is_empty() {
        println!("No matches found.");
    } else {
        for r in &results {
            let ocr_lbl = r
                .ocr_rank
                .map_or_else(|| "-".to_string(), |n| format!("#{n}"));
            let vec_lbl = r
                .visual_rank
                .map_or_else(|| "-".to_string(), |n| format!("#{n}"));
            println!(
                "[RRF {:.4} | OCR {} | Visual {}] {}",
                r.rrf_score, ocr_lbl, vec_lbl, r.path
            );
            if let Some(snip) = &r.snippet {
                println!("  {snip}");
            }
        }
    }

    println!("search time: {:.2?}", t0.elapsed());
    Ok(())
}

#[derive(Deserialize)]
struct SearchParams {
    q: Option<String>,
    mode: Option<String>,
}

#[derive(Deserialize)]
struct ImageParams {
    path: Option<String>,
}

#[derive(Deserialize)]
struct OpenBody {
    path: String,
}

async fn handle_root() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn handle_favicon() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "image/x-icon")], ICON_ICO)
}

async fn handle_logo() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "image/png")], LOGO_PNG)
}

#[derive(Serialize)]
struct SettingsResponse {
    folders: Vec<String>,
    theme: String,
    db_path: String,
    indexed_count: usize,
    version: String,
}

#[derive(Deserialize)]
struct SettingsUpdate {
    folders: Vec<String>,
    theme: String,
}

#[derive(Serialize)]
struct PickFolderResponse {
    path: Option<String>,
}

async fn handle_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let st = state.status.lock().unwrap().clone();
    Json(st)
}

async fn handle_recent(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let conn = state.db.lock().unwrap();
    let mut stmt = match conn.prepare(
        "SELECT path FROM images ORDER BY mtime DESC LIMIT 24",
    ) {
        Ok(s) => s,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let rows = match stmt.query_map([], |row| row.get::<_, String>(0)) {
        Ok(r) => r,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let mut list = Vec::new();
    for p in rows.flatten() {
        let filename = Path::new(&p)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&p)
            .to_string();
        list.push(SearchResult {
            path: p,
            filename,
            rrf_score: 0.0,
            ocr_rank: None,
            visual_rank: None,
            snippet: None,
        });
    }
    (StatusCode::OK, Json(list)).into_response()
}

async fn handle_get_settings(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = state.config.lock().unwrap().clone();
    let count: usize = {
        let conn = state.db.lock().unwrap();
        conn.query_row("SELECT COUNT(*) FROM images", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0) as usize
    };
    Json(SettingsResponse {
        folders: cfg.folders,
        theme: cfg.theme,
        db_path: db_path().to_string_lossy().to_string(),
        indexed_count: count,
        version: APP_VERSION.to_string(),
    })
}

async fn handle_post_settings(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SettingsUpdate>,
) -> impl IntoResponse {
    let mut normalized = Vec::new();
    for f in body.folders {
        let p = PathBuf::from(f.trim());
        if p.is_dir() {
            let norm = normalize_path(&p).unwrap_or_else(|_| p.to_string_lossy().to_string());
            if !normalized.contains(&norm) {
                normalized.push(norm);
            }
        }
    }
    let theme = if body.theme == "light" {
        "light".to_string()
    } else {
        "dark".to_string()
    };

    let new_cfg = AppConfig {
        folders: normalized.clone(),
        theme,
    };
    if let Err(e) = save_config(&new_cfg) {
        return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
    }
    *state.config.lock().unwrap() = new_cfg;

    let paths: Vec<PathBuf> = normalized.into_iter().map(PathBuf::from).collect();
    let _ = state.worker_tx.send(WorkerCmd::ReloadFolders(paths));
    StatusCode::OK.into_response()
}

async fn handle_pick_folder() -> impl IntoResponse {
    let picked = tokio::task::spawn_blocking(|| {
        rfd::FileDialog::new()
            .set_title("Select Screenshot Folder")
            .pick_folder()
            .map(|p| normalize_path(&p).unwrap_or_else(|_| p.to_string_lossy().to_string()))
    })
    .await
    .unwrap_or(None);

    Json(PickFolderResponse { path: picked })
}

#[derive(Deserialize)]
struct OpenUrlBody {
    url: String,
}

#[derive(Serialize)]
struct UpdateCheckResponse {
    current_version: String,
    latest_version: String,
    update_available: bool,
    download_url: Option<String>,
    release_url: String,
}

#[derive(Deserialize)]
struct InstallUpdateBody {
    download_url: String,
}

fn parse_semver(v: &str) -> (u32, u32, u32) {
    let trimmed = v.trim().trim_start_matches('v');
    let mut parts = trimmed.split('.').map(|s| s.parse::<u32>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

async fn handle_open_url(Json(body): Json<OpenUrlBody>) -> impl IntoResponse {
    if !body.url.starts_with("https://") {
        return (StatusCode::BAD_REQUEST, "Invalid URL").into_response();
    }
    open_url_in_browser(&body.url);
    StatusCode::OK.into_response()
}

async fn handle_check_update() -> impl IntoResponse {
    let res = tokio::task::spawn_blocking(|| -> Result<UpdateCheckResponse> {
        let mut resp = ureq::get("https://api.github.com/repos/jojin1709/searchy-img/releases/latest")
            .header("User-Agent", "SnapRecall")
            .header("Accept", "application/vnd.github+json")
            .call()
            .context("Failed to reach GitHub Releases API")?;
        let json: serde_json::Value = resp.body_mut().read_json()?;

        let tag = json["tag_name"].as_str().unwrap_or(APP_VERSION);
        let latest = tag.trim_start_matches('v').to_string();
        let release_url = json["html_url"]
            .as_str()
            .unwrap_or("https://github.com/jojin1709/searchy-img/releases/latest")
            .to_string();

        let mut download_url = None;
        if let Some(assets) = json["assets"].as_array() {
            for a in assets {
                if let Some(name) = a["name"].as_str()
                    && name.eq_ignore_ascii_case("SnapRecall-Setup.exe")
                {
                    download_url = a["browser_download_url"].as_str().map(|s| s.to_string());
                    break;
                }
            }
        }

        let update_available = parse_semver(&latest) > parse_semver(APP_VERSION);
        Ok(UpdateCheckResponse {
            current_version: APP_VERSION.to_string(),
            latest_version: latest,
            update_available,
            download_url,
            release_url,
        })
    })
    .await;

    match res {
        Ok(Ok(info)) => (StatusCode::OK, Json(info)).into_response(),
        Ok(Err(e)) => (StatusCode::BAD_GATEWAY, format!("{e:#}")).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn handle_install_update(Json(body): Json<InstallUpdateBody>) -> impl IntoResponse {
    if !body.download_url.starts_with("https://github.com/jojin1709/searchy-img/")
        && !body.download_url.starts_with("https://objects.githubusercontent.com/")
    {
        return (StatusCode::BAD_REQUEST, "Untrusted download URL").into_response();
    }

    let res = tokio::task::spawn_blocking(move || -> Result<PathBuf> {
        let mut resp = ureq::get(&body.download_url)
            .header("User-Agent", "SnapRecall")
            .call()
            .context("Failed to download installer")?;
        let bytes = resp.body_mut().read_to_vec()?;
        let out_path = env::temp_dir().join("SnapRecall-Setup.exe");
        std::fs::write(&out_path, bytes)?;
        Command::new(&out_path).spawn()?;
        Ok(out_path)
    })
    .await;

    match res {
        Ok(Ok(_)) => {
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(500));
                std::process::exit(0);
            });
            StatusCode::OK.into_response()
        }
        Ok(Err(e)) => (StatusCode::BAD_GATEWAY, format!("{e:#}")).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn handle_reindex(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let _ = state.worker_tx.send(WorkerCmd::SyncNow);
    StatusCode::OK.into_response()
}

async fn handle_search(
    State(state): State<Arc<AppState>>,
    Query(params): Query<SearchParams>,
) -> impl IntoResponse {
    let q = params.q.unwrap_or_default();
    let q = q.trim().to_string();
    if q.is_empty() {
        return (StatusCode::OK, Json(Vec::<SearchResult>::new())).into_response();
    }

    let mut mode = match params.mode.as_deref().unwrap_or("hybrid") {
        m => match parse_search_mode(m) {
            Ok(parsed) => parsed,
            Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
        },
    };

    // If CLIP text model is still loading in background, fall back to FTS5 OCR text search
    let model_ready = state.text_model.lock().unwrap().is_some();
    if !model_ready && mode == SearchMode::Hybrid {
        mode = SearchMode::Text;
    } else if !model_ready && mode == SearchMode::Visual {
        return (StatusCode::OK, Json(Vec::<SearchResult>::new())).into_response();
    }

    let state_clone = state.clone();
    let res = tokio::task::spawn_blocking(move || {
        let model_guard = state_clone.text_model.lock().unwrap();
        let text_model_ref = model_guard.as_ref();
        // Run with pre-loaded model if available
        let vec_hits = match mode {
            SearchMode::Hybrid | SearchMode::Visual => {
                if text_model_ref.is_some() {
                    // TextEmbedding::embed requires &mut self, so we only hold lock briefly
                    drop(model_guard);
                    let mut guard = state_clone.text_model.lock().unwrap();
                    let m = guard.as_mut().unwrap();
                    let embs = m.embed(vec![q.as_str()], None)?;
                    let query_emb = embs
                        .into_iter()
                        .next()
                        .context("CLIP TextEmbedding returned empty result")?;
                    drop(guard);
                    if query_emb.len() != CLIP_DIM {
                        bail!("Expected {CLIP_DIM}-dim query embedding, got {}", query_emb.len());
                    }
                    let conn = state_clone.db.lock().unwrap();
                    let mut stmt = conn.prepare(
                        "SELECT path, distance
                         FROM images_vec
                         WHERE embedding MATCH ?1 AND k = ?2
                         ORDER BY distance",
                    )?;
                    let mut rows = stmt.query(params![query_emb.as_slice().as_bytes(), 30i64])?;
                    let mut hits = Vec::new();
                    let mut rank = 1usize;
                    while let Some(row) = rows.next()? {
                        hits.push(VecHit {
                            path: row.get(0)?,
                            rank,
                        });
                        rank += 1;
                    }
                    hits
                } else {
                    Vec::new()
                }
            }
            SearchMode::Text => Vec::new(),
        };

        let fts_hits = match mode {
            SearchMode::Hybrid | SearchMode::Text => {
                let conn = state_clone.db.lock().unwrap();
                query_fts(&conn, &q, 30)?
            }
            SearchMode::Visual => Vec::new(),
        };

        let mut by_path: HashMap<String, SearchResult> = HashMap::new();
        for hit in fts_hits {
            let rrf = 1.0 / (RRF_K + hit.rank as f64);
            let filename = Path::new(&hit.path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&hit.path)
                .to_string();
            let entry = by_path.entry(hit.path.clone()).or_insert(SearchResult {
                path: hit.path,
                filename,
                rrf_score: 0.0,
                ocr_rank: None,
                visual_rank: None,
                snippet: None,
            });
            entry.rrf_score += rrf;
            entry.ocr_rank = Some(hit.rank);
            entry.snippet = Some(hit.snippet);
        }

        for hit in vec_hits {
            let rrf = 1.0 / (RRF_K + hit.rank as f64);
            let filename = Path::new(&hit.path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&hit.path)
                .to_string();
            let entry = by_path.entry(hit.path.clone()).or_insert(SearchResult {
                path: hit.path,
                filename,
                rrf_score: 0.0,
                ocr_rank: None,
                visual_rank: None,
                snippet: None,
            });
            entry.rrf_score += rrf;
            entry.visual_rank = Some(hit.rank);
        }

        let mut results: Vec<SearchResult> = by_path.into_values().collect();
        results.sort_by(|a, b| {
            b.rrf_score
                .partial_cmp(&a.rrf_score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.path.cmp(&b.path))
        });
        results.truncate(15);
        Ok::<Vec<SearchResult>, anyhow::Error>(results)
    })
    .await;

    match res {
        Ok(Ok(list)) => (StatusCode::OK, Json(list)).into_response(),
        Ok(Err(e)) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{e}")).into_response(),
    }
}

fn content_type_for_path(path: &str) -> &'static str {
    match Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        _ => "application/octet-stream",
    }
}

async fn handle_image(
    State(state): State<Arc<AppState>>,
    Query(params): Query<ImageParams>,
) -> impl IntoResponse {
    let Some(path) = params.path else {
        return (StatusCode::BAD_REQUEST, "Missing path").into_response();
    };

    let allowed = {
        let conn = state.db.lock().unwrap();
        conn.query_row(
            "SELECT 1 FROM images WHERE path = ?1 LIMIT 1",
            params![path],
            |_| Ok(()),
        )
        .optional()
    };

    match allowed {
        Ok(Some(())) => {}
        Ok(None) => return (StatusCode::NOT_FOUND, "Image not indexed").into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }

    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let ct = content_type_for_path(&path);
            ([(header::CONTENT_TYPE, ct)], bytes).into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "Image file not found").into_response(),
    }
}

async fn handle_open(
    State(state): State<Arc<AppState>>,
    Json(body): Json<OpenBody>,
) -> impl IntoResponse {
    let allowed = {
        let conn = state.db.lock().unwrap();
        conn.query_row(
            "SELECT 1 FROM images WHERE path = ?1 LIMIT 1",
            params![body.path],
            |_| Ok(()),
        )
        .optional()
    };

    match allowed {
        Ok(Some(())) => {}
        Ok(None) => return (StatusCode::NOT_FOUND, "Image not indexed").into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }

    let arg = format!("/select,{}", body.path);
    match Command::new("explorer.exe").arg(arg).spawn() {
        Ok(_) => StatusCode::OK.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

fn is_relevant_event(ev: &notify::Result<notify::Event>) -> bool {
    let Ok(event) = ev else {
        return false;
    };
    if matches!(
        event.kind,
        notify::EventKind::Access(_) | notify::EventKind::Other
    ) {
        return false;
    }
    event.paths.iter().any(|p| is_supported_image(p))
}

fn webview_data_dir() -> Option<PathBuf> {
    app_data_dir().map(|d| {
        let p = d.join("webview2");
        let _ = std::fs::create_dir_all(&p);
        p
    })
}

fn load_window_icon() -> Option<Icon> {
    let img = image::load_from_memory(LOGO_PNG).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    Icon::from_rgba(img.into_raw(), w, h).ok()
}

fn prune_outside_folders(db: &Mutex<Connection>, folders: &[PathBuf]) -> Result<usize> {
    let norm_roots: Vec<String> = folders
        .iter()
        .filter_map(|f| normalize_path(f).ok())
        .collect();
    let mut conn = db.lock().unwrap();
    let all_paths: Vec<String> = {
        let mut stmt = conn.prepare("SELECT path FROM images")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.filter_map(|r| r.ok()).collect()
    };
    let mut pruned = 0usize;
    let tx = conn.transaction()?;
    {
        let mut del_img = tx.prepare("DELETE FROM images WHERE path = ?1")?;
        let mut del_fts = tx.prepare("DELETE FROM images_fts WHERE path = ?1")?;
        let mut del_vec = tx.prepare("DELETE FROM images_vec WHERE path = ?1")?;
        for path in all_paths {
            let keep = norm_roots.iter().any(|root| is_under_root(&path, root));
            if !keep {
                del_img.execute(params![path])?;
                del_fts.execute(params![path])?;
                del_vec.execute(params![path])?;
                pruned += 1;
            }
        }
    }
    tx.commit()?;
    Ok(pruned)
}

fn sync_folders(
    folders: &[PathBuf],
    db: &Mutex<Connection>,
    img_model: &mut ImageEmbedding,
    status: &Arc<Mutex<ServerStatus>>,
) {
    let _ = prune_outside_folders(db, folders);
    for folder in folders {
        if !folder.is_dir() {
            continue;
        }
        {
            let mut st = status.lock().unwrap();
            st.phase = "indexing".to_string();
            st.message = format!("Scanning {}...", folder.display());
            st.done = 0;
            st.total = 0;
            st.percent = 0;
            st.rate = 0.0;
        }
        if let Err(e) = index_folder_with_db(folder, db, Some(img_model), true, Some(status)) {
            eprintln!("[Indexer] Error scanning {}: {e:#}", folder.display());
        }
    }
    let total_count: usize = {
        let conn = db.lock().unwrap();
        conn.query_row("SELECT COUNT(*) FROM images", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0) as usize
    };
    let mut st = status.lock().unwrap();
    st.phase = "ready".to_string();
    st.done = total_count;
    st.total = total_count;
    st.percent = 100;
    st.rate = 0.0;
    st.indexed_count = total_count;
    st.message = format!("Ready · {total_count} screenshots indexed");
}

fn start_server_and_watcher(default_folder: PathBuf, port: u16) -> Result<tokio::runtime::Runtime> {
    let addr = format!("127.0.0.1:{port}");
    let conn = open_db()?;
    let initial_count: usize = conn
        .query_row("SELECT COUNT(*) FROM images", [], |r| r.get::<_, i64>(0))
        .unwrap_or(0) as usize;
    let db = Arc::new(Mutex::new(conn));
    let text_model: Arc<Mutex<Option<TextEmbedding>>> = Arc::new(Mutex::new(None));
    let cfg = load_config(&default_folder);
    let initial_folders: Vec<PathBuf> = cfg.folders.iter().map(PathBuf::from).collect();
    let config = Arc::new(Mutex::new(cfg));
    let status = Arc::new(Mutex::new(ServerStatus {
        phase: "loading".to_string(),
        message: "Loading CLIP models (first run downloads ~600 MB)...".to_string(),
        done: 0,
        total: 0,
        percent: 0,
        rate: 0.0,
        indexed_count: initial_count,
    }));
    let (worker_tx, worker_rx) = mpsc::channel::<WorkerCmd>();

    let state = Arc::new(AppState {
        db: db.clone(),
        text_model: text_model.clone(),
        status: status.clone(),
        config,
        worker_tx,
    });

    std::thread::spawn(move || {
        let mut img_model = match new_clip_image_model() {
            Ok(m) => m,
            Err(e) => {
                let mut st = status.lock().unwrap();
                st.phase = "error".to_string();
                st.message = format!("CLIP image model error: {e:#}");
                eprintln!("{}", st.message);
                return;
            }
        };

        match new_clip_text_model() {
            Ok(tm) => {
                *text_model.lock().unwrap() = Some(tm);
            }
            Err(e) => {
                let mut st = status.lock().unwrap();
                st.phase = "error".to_string();
                st.message = format!("CLIP text model error: {e:#}");
                eprintln!("{}", st.message);
                return;
            }
        }

        let mut active_folders = initial_folders;
        sync_folders(&active_folders, &db, &mut img_model, &status);

        let (fs_tx, fs_rx) = mpsc::channel::<notify::Result<notify::Event>>();
        let mut watcher = notify::recommended_watcher(fs_tx).ok();
        if let Some(w) = watcher.as_mut() {
            for f in &active_folders {
                if f.is_dir() {
                    let _ = w.watch(f, RecursiveMode::Recursive);
                }
            }
        }

        let debounce = Duration::from_millis(WATCHER_DEBOUNCE_MS);
        let mut pending_fs = false;
        let mut last_fs = Instant::now();

        loop {
            if let Ok(cmd) = worker_rx.try_recv() {
                match cmd {
                    WorkerCmd::SyncNow => {
                        sync_folders(&active_folders, &db, &mut img_model, &status);
                    }
                    WorkerCmd::ReloadFolders(new_folders) => {
                        if let Some(w) = watcher.as_mut() {
                            for f in &active_folders {
                                let _ = w.unwatch(f);
                            }
                            for f in &new_folders {
                                if f.is_dir() {
                                    let _ = w.watch(f, RecursiveMode::Recursive);
                                }
                            }
                        }
                        active_folders = new_folders;
                        sync_folders(&active_folders, &db, &mut img_model, &status);
                    }
                }
                pending_fs = false;
                continue;
            }

            match fs_rx.recv_timeout(Duration::from_millis(250)) {
                Ok(ev) => {
                    if is_relevant_event(&ev) {
                        pending_fs = true;
                        last_fs = Instant::now();
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if pending_fs && last_fs.elapsed() >= debounce {
                        pending_fs = false;
                        sync_folders(&active_folders, &db, &mut img_model, &status);
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    let rt = tokio::runtime::Runtime::new()?;
    let std_listener = std::net::TcpListener::bind(&addr)
        .with_context(|| format!("Failed to bind to {addr}"))?;
    std_listener.set_nonblocking(true)?;

    rt.spawn(async move {
        let listener = tokio::net::TcpListener::from_std(std_listener)
            .expect("Failed to convert TcpListener");
        let app = axum::Router::new()
            .route("/", get(handle_root))
            .route("/favicon.ico", get(handle_favicon))
            .route("/logo.png", get(handle_logo))
            .route("/api/status", get(handle_status))
            .route("/api/recent", get(handle_recent))
            .route("/api/settings", get(handle_get_settings).post(handle_post_settings))
            .route("/api/pick-folder", post(handle_pick_folder))
            .route("/api/reindex", post(handle_reindex))
            .route("/api/open-url", post(handle_open_url))
            .route("/api/check-update", get(handle_check_update))
            .route("/api/install-update", post(handle_install_update))
            .route("/api/search", get(handle_search))
            .route("/api/image", get(handle_image))
            .route("/api/open", post(handle_open))
            .with_state(state);
        let _ = axum::serve(listener, app).await;
    });

    Ok(rt)
}

fn cmd_gui(folder: &Path, port: u16) -> Result<()> {
    let addr = format!("127.0.0.1:{port}");
    let url = format!("http://{addr}");

    // Keep background server runtime alive if we're the first instance
    let _rt = if std::net::TcpListener::bind(&addr).is_ok() {
        Some(start_server_and_watcher(folder.to_path_buf(), port)?)
    } else {
        None
    };

    let initial_theme = load_config(folder).theme;
    let is_dark = initial_theme == "dark";
    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("SnapRecall")
        .with_inner_size(LogicalSize::new(1180.0, 780.0))
        .with_min_inner_size(LogicalSize::new(720.0, 520.0))
        .with_theme(Some(if is_dark { Theme::Dark } else { Theme::Light }))
        .with_window_icon(load_window_icon())
        .build(&event_loop)?;

    let mut web_ctx = WebContext::new(webview_data_dir());
    let _webview = WebViewBuilder::new_with_web_context(&mut web_ctx)
        .with_url(&url)
        .with_background_color(if is_dark { (0, 0, 0, 255) } else { (244, 245, 247, 255) })
        .build(&window)?;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            *control_flow = ControlFlow::Exit;
            std::process::exit(0);
        }
    });
}

fn cmd_serve(folder: &Path, port: u16, reuse_if_running: bool) -> Result<()> {
    let addr = format!("127.0.0.1:{port}");
    let url = format!("http://{addr}");

    if reuse_if_running && std::net::TcpListener::bind(&addr).is_err() {
        open_url_in_browser(&url);
        return Ok(());
    }

    let rt = start_server_and_watcher(folder.to_path_buf(), port)?;
    println!("Serving Spotlight UI at {url}");
    open_url_in_browser(&url);
    rt.block_on(async {
        std::future::pending::<()>().await;
    });
    Ok(())
}
