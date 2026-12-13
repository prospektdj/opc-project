//! Local web interface: pick an .mp4 from disk -> upload -> transcribe ->
//! cut into clips (default 59 s) -> burn captions into each clip.
//!
//! Started with `clipcaps --serve` (binds 127.0.0.1:8080 by default).
//! Each job runs in its own thread and calls this same binary for the
//! per-clip rendering, so the CLI and the web UI share one code path.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

/// Largest accepted upload (4 GiB).
const MAX_UPLOAD_BYTES: u64 = 4 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
pub struct JobRequest {
    /// Id returned by POST /api/upload
    pub id: String,
    #[serde(default = "default_style")]
    pub style: String,
    #[serde(default)]
    pub vertical: bool,
    #[serde(default = "default_clip_len")]
    pub clip_len: f64,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default)]
    pub language: String,
    /// Range of the source to cut, in seconds. end = 0 means "to the end".
    #[serde(default)]
    pub start: f64,
    #[serde(default)]
    pub end: f64,
    #[serde(default = "default_captions")]
    pub captions: bool,
}

fn default_captions() -> bool { true }

fn default_style() -> String { "karaoke".into() }
fn default_clip_len() -> f64 { 59.0 }
fn default_model() -> String { "base".into() }

#[derive(Debug, Clone, Serialize)]
pub struct Job {
    pub id: String,
    /// uploaded | transcribing | rendering | done | error
    pub status: String,
    pub message: String,
    pub clips: Vec<String>, // file names inside the job dir
}

pub type Jobs = Arc<Mutex<HashMap<String, Job>>>;

static COUNTER: AtomicU64 = AtomicU64::new(1);

const INDEX_HTML: &str = include_str!("index.html");

pub fn serve(addr: &str, jobs_root: PathBuf) -> Result<()> {
    fs::create_dir_all(&jobs_root)?;
    let server = tiny_http::Server::http(addr)
        .map_err(|e| anyhow::anyhow!("nie mogę uruchomić serwera na {addr}: {e}"))?;
    let jobs: Jobs = Arc::new(Mutex::new(HashMap::new()));
    println!("clipcaps UI: http://{addr}");
    open_browser(&format!("http://{addr}"));

    for mut req in server.incoming_requests() {
        let url = req.url().to_string();
        let method = req.method().clone();
        let (path, query) = url.split_once('?').unwrap_or((&url, ""));

        let response = match (method, path) {
            (tiny_http::Method::Get, "/") => html(INDEX_HTML),

            // Raw body upload: the file is streamed straight to disk.
            (tiny_http::Method::Post, "/api/upload") => {
                match upload(&mut req, query, &jobs, &jobs_root) {
                    Ok(job) => json(200, &job),
                    Err(e) => json_err(400, &format!("{e:#}")),
                }
            }

            (tiny_http::Method::Post, "/api/jobs") => {
                let mut body = String::new();
                if req.as_reader().read_to_string(&mut body).is_err() {
                    json_err(400, "nieczytelne body")
                } else {
                    match serde_json::from_str::<JobRequest>(&body) {
                        Ok(job_req) => match start_job(job_req, &jobs, &jobs_root) {
                            Ok(job) => json(200, &job),
                            Err(e) => json_err(400, &format!("{e:#}")),
                        },
                        Err(e) => json_err(400, &format!("zły JSON: {e}")),
                    }
                }
            }

            (tiny_http::Method::Get, p) if p.starts_with("/api/jobs/") => {
                let id = &p["/api/jobs/".len()..];
                match jobs.lock().unwrap().get(id) {
                    Some(job) => json(200, job),
                    None => json_err(404, "nie ma takiego zadania"),
                }
            }

            (tiny_http::Method::Get, p) if p.starts_with("/files/") => {
                match serve_file(&jobs_root, &p["/files/".len()..]) {
                    Ok(resp) => resp,
                    Err(_) => json_err(404, "brak pliku"),
                }
            }

            _ => json_err(404, "nie ma takiej strony"),
        };
        let _ = req.respond(response);
    }
    Ok(())
}

/// Best-effort: open the UI in the default browser.
fn open_browser(url: &str) {
    let result = if cfg!(windows) {
        Command::new("cmd").args(["/C", "start", "", url]).spawn()
    } else if cfg!(target_os = "macos") {
        Command::new("open").arg(url).spawn()
    } else {
        Command::new("xdg-open").arg(url).spawn()
    };
    let _ = result;
}

type Resp = tiny_http::Response<std::io::Cursor<Vec<u8>>>;

fn html(body: &str) -> Resp {
    tiny_http::Response::from_string(body).with_header(header("Content-Type", "text/html; charset=utf-8"))
}

fn json<T: Serialize>(code: u16, v: &T) -> Resp {
    tiny_http::Response::from_string(serde_json::to_string(v).unwrap_or_default())
        .with_status_code(code)
        .with_header(header("Content-Type", "application/json"))
}

fn json_err(code: u16, msg: &str) -> Resp {
    json(code, &serde_json::json!({ "error": msg }))
}

fn header(k: &str, v: &str) -> tiny_http::Header {
    tiny_http::Header::from_bytes(k.as_bytes(), v.as_bytes()).unwrap()
}

/// Reads `?filename=...` from the query string (URL-decoding %XX and '+').
fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| percent_decode(v))
    })
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                let hex = std::str::from_utf8(&b[i + 1..i + 3]).ok();
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(v) => {
                        out.push(v);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// POST /api/upload?filename=clip.mp4  (body = raw file bytes)
fn upload(
    req: &mut tiny_http::Request,
    query: &str,
    jobs: &Jobs,
    root: &Path,
) -> Result<Job> {
    let filename = query_param(query, "filename").context("brak nazwy pliku")?;
    if !filename.to_lowercase().ends_with(".mp4") {
        bail!("obsługiwany jest tylko format .mp4");
    }

    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let id = format!("{}-{}", now_secs(), n);
    let dir = root.join(&id);
    fs::create_dir_all(&dir)?;
    let target = dir.join("source.mp4");

    // Stream to disk, refusing anything over the size limit.
    let written = {
        let mut file = fs::File::create(&target)?;
        let mut limited = req.as_reader().take(MAX_UPLOAD_BYTES + 1);
        std::io::copy(&mut limited, &mut file)?
    };
    if written > MAX_UPLOAD_BYTES {
        let _ = fs::remove_dir_all(&dir);
        bail!("plik jest za duży (limit 4 GB)");
    }
    if written == 0 {
        let _ = fs::remove_dir_all(&dir);
        bail!("plik jest pusty");
    }

    let job = Job {
        id: id.clone(),
        status: "uploaded".into(),
        message: format!("wgrano {filename}"),
        clips: vec![],
    };
    jobs.lock().unwrap().insert(id, job.clone());
    Ok(job)
}

fn serve_file(root: &Path, rel: &str) -> Result<Resp> {
    // rel = "<job id>/<file>"; reject anything that could escape the jobs dir.
    let mut parts = rel.split('/');
    let (Some(id), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        bail!("bad path");
    };
    for s in [id, name] {
        if s.is_empty() || s.contains("..") || !s.chars().all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c)) {
            bail!("bad path");
        }
    }
    let bytes = fs::read(root.join(id).join(name))?;
    let ctype = if name.ends_with(".mp4") {
        "video/mp4"
    } else if name.ends_with(".srt") {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    };
    Ok(tiny_http::Response::from_data(bytes).with_header(header("Content-Type", ctype)))
}

fn start_job(req: JobRequest, jobs: &Jobs, root: &Path) -> Result<Job> {
    if !req.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        bail!("nieprawidłowy identyfikator wgrania");
    }
    let dir = root.join(&req.id);
    if !dir.join("source.mp4").exists() {
        bail!("nie ma wgranego pliku — wyślij go ponownie");
    }
    if req.start < 0.0 || req.end < 0.0 || (req.end > 0.0 && req.end <= req.start) {
        bail!("nieprawidłowy zakres czasu");
    }
    if !(5.0..=600.0).contains(&req.clip_len) {
        bail!("długość fragmentu: od 5 do 600 sekund");
    }
    if !["karaoke", "pop", "classic"].contains(&req.style.as_str()) {
        bail!("nieznany styl napisów");
    }

    set_state(jobs, &req.id, "transcribing", "transkrypcja (faster-whisper)");
    let job = jobs.lock().unwrap().get(&req.id).cloned().context("nie ma takiego wgrania")?;

    let jobs2 = Arc::clone(jobs);
    let id = req.id.clone();
    thread::spawn(move || {
        let result = run_job(&id, &req, &dir, &jobs2);
        let mut map = jobs2.lock().unwrap();
        if let Some(j) = map.get_mut(&id) {
            match result {
                Ok(clips) => {
                    j.status = "done".into();
                    j.message = format!("gotowe: {} fragmentów", clips.len());
                    j.clips = clips;
                }
                Err(e) => {
                    j.status = "error".into();
                    j.message = format!("{e:#}");
                }
            }
        }
    });
    Ok(job)
}

fn set_state(jobs: &Jobs, id: &str, status: &str, message: &str) {
    if let Some(j) = jobs.lock().unwrap().get_mut(id) {
        j.status = status.into();
        j.message = message.into();
    }
}

fn run_job(id: &str, req: &JobRequest, dir: &Path, jobs: &Jobs) -> Result<Vec<String>> {
    let source = dir.join("source.mp4");

    // 1. transcribe -> words.json
    set_state(jobs, id, "transcribing", "transkrypcja (faster-whisper)");
    let words_path = dir.join("words.json");
    let script = transcriber_script();
    let (py_prog, py_args) = python_command();
    let mut cmd = Command::new(&py_prog);
    cmd.args(&py_args);
    // Isolate the transcriber from the user's own Python packages (%APPDATA%\Python),
    // which come before the bundled site-packages and can shadow them (e.g. an old `av`).
    cmd.env("PYTHONNOUSERSITE", "1").env_remove("PYTHONPATH");
    cmd.arg(&script).arg(&source).arg("-o").arg(&words_path).args(["--model", &req.model]);
    if !req.language.is_empty() {
        cmd.args(["--language", &req.language]);
    }
    let out = cmd.output().with_context(|| {
        format!(
            "nie mogę uruchomić Pythona ({}). Zainstaluj Python 3 z python.org (zaznacz „Add to PATH”) i `pip install faster-whisper`, albo ustaw CLIPCAPS_PYTHON",
            py_prog.display()
        )
    })?;
    if !out.status.success() {
        bail!(
            "transkrypcja nie powiodła się: {}",
            String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("")
        );
    }

    // 2. range to cut
    let total_len = probe_duration(&source)?;
    let range_start = req.start.clamp(0.0, total_len);
    let range_end = if req.end > range_start { req.end.min(total_len) } else { total_len };
    let duration = range_end - range_start;
    if duration < 3.0 {
        bail!("zakres jest za krótki (minimum 3 sekundy)");
    }

    // 3. cut into clips and render each one by calling this binary
    let exe = std::env::current_exe()?;
    let mut clips = Vec::new();
    let total = (duration / req.clip_len).ceil() as usize;
    for i in 0..total {
        let start = range_start + i as f64 * req.clip_len;
        let end = (range_start + (i + 1) as f64 * req.clip_len).min(range_end);
        if end - start < 3.0 {
            continue; // too short to be a useful clip
        }
        set_state(jobs, id, "rendering", &format!("fragment {}/{}", i + 1, total));
        let name = format!("clip_{:02}.mp4", i + 1);
        let mut c = Command::new(&exe);
        c.arg(&source).arg("-w").arg(&words_path)
            .arg("--start").arg(format!("{start:.3}"))
            .arg("--end").arg(format!("{end:.3}"))
            .arg("--style").arg(&req.style)
            .arg("-o").arg(dir.join(&name));
        if req.captions {
            c.arg("--srt");
        } else {
            c.arg("--no-captions");
        }
        if req.vertical {
            c.arg("--vertical");
        }
        let out = c.output().context("nie mogę uruchomić renderera")?;
        if !out.status.success() {
            bail!(
                "render fragmentu {} nie powiódł się: {}",
                i + 1,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        clips.push(name);
    }
    if clips.is_empty() {
        bail!("wideo za krótkie na fragmenty");
    }
    Ok(clips)
}

/// tools/transcribe_to_words.py next to the executable, else the source tree.
fn transcriber_script() -> PathBuf {
    let beside_exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("tools").join("transcribe_to_words.py")));
    match beside_exe {
        Some(p) if p.exists() => p,
        _ => Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/transcribe_to_words.py"),
    }
}

/// Python interpreter as (program, leading args). Order:
///  1. `python\python.exe` bundled next to clipcaps.exe (portable build),
///  2. $CLIPCAPS_PYTHON,
///  3. the first working candidate on PATH (`py -3`, `python`, `python3`).
/// On Windows `python` is often a Microsoft Store stub, so candidates are tested.
pub fn python_command() -> (PathBuf, Vec<String>) {
    static CHOSEN: std::sync::OnceLock<(PathBuf, Vec<String>)> = std::sync::OnceLock::new();
    CHOSEN
        .get_or_init(|| {
            if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
                let bundled = dir.join("python").join(if cfg!(windows) { "python.exe" } else { "bin/python3" });
                if bundled.exists() {
                    return (bundled, vec![]);
                }
            }
            if let Ok(p) = std::env::var("CLIPCAPS_PYTHON") {
                return (PathBuf::from(p), vec![]);
            }
            let candidates: &[(&str, &[&str])] = if cfg!(windows) {
                &[("py", &["-3"]), ("python", &[]), ("python3", &[])]
            } else {
                &[("python3", &[]), ("python", &[])]
            };
            for (prog, pre) in candidates {
                let ok = Command::new(prog)
                    .args(*pre)
                    .arg("--version")
                    .output()
                    .map(|o| {
                        o.status.success()
                            && (String::from_utf8_lossy(&o.stdout).contains("Python 3")
                                || String::from_utf8_lossy(&o.stderr).contains("Python 3"))
                    })
                    .unwrap_or(false);
                if ok {
                    return (PathBuf::from(prog), pre.iter().map(|s| s.to_string()).collect());
                }
            }
            (PathBuf::from(candidates[0].0), candidates[0].1.iter().map(|s| s.to_string()).collect())
        })
        .clone()
}

fn probe_duration(path: &Path) -> Result<f64> {
    let out = Command::new(crate::tool_path("ffprobe"))
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .context("ffprobe")?;
    let s = String::from_utf8_lossy(&out.stdout);
    s.trim().parse::<f64>().context("nie mogę odczytać długości wideo")
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
