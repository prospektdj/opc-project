//! clipcaps — OpusClip-style auto captions for video clips.
//!
//! Pipeline:
//!   1. Read word-level timestamps (JSON produced by a transcriber, see README).
//!   2. Group words into short caption lines.
//!   3. Render an ASS subtitle file (styles: karaoke, pop, classic) and/or SRT.
//!   4. Burn captions into the video with ffmpeg, optionally cropping to 9:16
//!      and trimming to a time range.

use anyhow::{bail, Context, Result};
use clap::{Parser, ValueEnum};
use serde::Deserialize;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

mod web;

#[derive(Debug, Clone, Deserialize)]
pub struct Word {
    pub text: String,
    /// seconds
    pub start: f64,
    /// seconds
    pub end: f64,
}

#[derive(Debug, Clone)]
pub struct Caption {
    pub start: f64,
    pub end: f64,
    pub words: Vec<Word>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Style {
    /// Words are highlighted one by one as they are spoken.
    Karaoke,
    /// Whole caption pops in with a scale animation.
    Pop,
    /// Plain subtitles on a translucent box.
    Classic,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Position {
    Bottom,
    Center,
    Top,
}

#[derive(Parser, Debug)]
#[command(name = "clipcaps", version, about = "Styled auto-captions for video clips")]
struct Cli {
    /// Input video file (not needed with --serve)
    input: Option<PathBuf>,

    /// Word timestamps JSON: [{"text": "...", "start": 0.0, "end": 0.4}, ...]
    #[arg(short, long)]
    words: Option<PathBuf>,

    /// Start the web interface (paste a YouTube link in the browser)
    #[arg(long)]
    serve: bool,

    /// Address for --serve
    #[arg(long, default_value = "127.0.0.1:8080")]
    addr: String,

    /// Directory where web jobs store their files
    #[arg(long, default_value = "jobs")]
    jobs_dir: PathBuf,

    /// Output video (default: <input>_captioned.mp4)
    #[arg(short, long)]
    output: Option<PathBuf>,

    #[arg(long, value_enum, default_value_t = Style::Karaoke)]
    style: Style,

    /// Crop to 9:16 (Shorts / Reels / TikTok) and output 1080x1920
    #[arg(long)]
    vertical: bool,

    /// Output size WxH (overrides --vertical sizing)
    #[arg(long)]
    size: Option<String>,

    #[arg(long, default_value = "Arial")]
    font: String,

    /// Font size in pixels (default: 4.5% of output height)
    #[arg(long)]
    font_size: Option<u32>,

    #[arg(long, value_enum, default_value_t = Position::Bottom)]
    position: Position,

    #[arg(long, default_value_t = 4)]
    max_words: usize,

    #[arg(long, default_value_t = 28)]
    max_chars: usize,

    /// Clip start in seconds
    #[arg(long)]
    start: Option<f64>,

    /// Clip end in seconds
    #[arg(long)]
    end: Option<f64>,

    /// Also write an .srt next to the output
    #[arg(long)]
    srt: bool,

    /// Only write the .srt file and exit
    #[arg(long)]
    srt_only: bool,

    /// Keep the generated .ass file next to the output
    #[arg(long)]
    keep_ass: bool,

    /// Skip burning captions (only crop / trim)
    #[arg(long)]
    no_captions: bool,

    #[arg(long, default_value_t = 20)]
    crf: u8,

    #[arg(long, default_value = "veryfast")]
    preset: String,
}

// ---------------------------------------------------------------------------
// Grouping
// ---------------------------------------------------------------------------

pub struct GroupOpts {
    pub max_words: usize,
    pub max_chars: usize,
    pub max_duration: f64,
    pub pause_break: f64,
}

/// Split words into caption lines. A new line starts when the current one is
/// full (words / chars / duration), when there is a pause, or after sentence end.
pub fn group_captions(words: &[Word], opts: &GroupOpts) -> Vec<Caption> {
    let mut out: Vec<Caption> = Vec::new();
    let mut cur: Vec<Word> = Vec::new();

    fn flush(cur: &mut Vec<Word>, out: &mut Vec<Caption>) {
        if let (Some(first), Some(last)) = (cur.first(), cur.last()) {
            out.push(Caption {
                start: first.start,
                end: last.end,
                words: cur.clone(),
            });
            cur.clear();
        }
    }

    let mut prev_end: Option<f64> = None;
    for w in words {
        if !cur.is_empty() {
            let pause = prev_end.map(|p| w.start - p).unwrap_or(0.0);
            let chars: usize = cur.iter().map(|x| x.text.chars().count() + 1).sum::<usize>()
                + w.text.chars().count();
            let too_long = (w.end - cur[0].start) > opts.max_duration;
            if cur.len() >= opts.max_words || chars > opts.max_chars || too_long || pause > opts.pause_break {
                flush(&mut cur, &mut out);
            }
        }
        cur.push(w.clone());
        prev_end = Some(w.end);
        if w.text.ends_with(['.', '!', '?', '…']) {
            flush(&mut cur, &mut out);
        }
    }
    flush(&mut cur, &mut out);
    out
}

// ---------------------------------------------------------------------------
// ASS rendering
// ---------------------------------------------------------------------------

pub struct StyleSpec {
    pub primary: &'static str,
    pub secondary: &'static str,
    pub outline: &'static str,
    pub back: &'static str,
    pub bold: i32,
    pub outline_w: u32,
    pub shadow: u32,
    pub border_style: u32,
}

pub fn style_spec(style: Style) -> StyleSpec {
    match style {
        Style::Karaoke => StyleSpec {
            primary: "&H00FFFFFF",
            secondary: "&H0000FFFF", // yellow highlight
            outline: "&H00000000",
            back: "&H80000000",
            bold: -1,
            outline_w: 4,
            shadow: 1,
            border_style: 1,
        },
        Style::Pop => StyleSpec {
            primary: "&H00FFFFFF",
            secondary: "&H00FFFFFF",
            outline: "&H00000000",
            back: "&H00000000",
            bold: -1,
            outline_w: 5,
            shadow: 0,
            border_style: 1,
        },
        Style::Classic => StyleSpec {
            primary: "&H00FFFFFF",
            secondary: "&H00FFFFFF",
            outline: "&H00000000",
            back: "&HA0000000",
            bold: 0,
            outline_w: 1,
            shadow: 0,
            border_style: 3,
        },
    }
}

fn ass_time(t: f64) -> String {
    let cs = (t.max(0.0) * 100.0).round() as u64;
    let h = cs / 360_000;
    let m = (cs % 360_000) / 6000;
    let s = (cs % 6000) / 100;
    let c = cs % 100;
    format!("{h}:{m:02}:{s:02}.{c:02}")
}

fn srt_time(t: f64) -> String {
    let ms = (t.max(0.0) * 1000.0).round() as u64;
    let h = ms / 3_600_000;
    let m = (ms % 3_600_000) / 60_000;
    let s = (ms % 60_000) / 1000;
    let r = ms % 1000;
    format!("{h:02}:{m:02}:{s:02},{r:03}")
}

/// Escape characters that have meaning in ASS override blocks.
fn ass_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('{', "(")
        .replace('}', ")")
        .replace('\n', " ")
}

pub struct AssOpts<'a> {
    pub style: Style,
    pub width: u32,
    pub height: u32,
    pub font: &'a str,
    pub font_size: u32,
    pub position: Position,
    pub time_offset: f64,
}

pub fn build_ass(captions: &[Caption], o: &AssOpts) -> String {
    let st = style_spec(o.style);
    let align = match o.position {
        Position::Bottom => 2,
        Position::Center => 5,
        Position::Top => 8,
    };
    let margin_v = match o.position {
        Position::Bottom => (o.height as f64 * 0.12) as u32,
        _ => (o.height as f64 * 0.05) as u32,
    };

    let mut s = String::new();
    let _ = writeln!(s, "[Script Info]\nScriptType: v4.00+\nPlayResX: {}\nPlayResY: {}\nWrapStyle: 2\nScaledBorderAndShadow: yes\n", o.width, o.height);
    s.push_str("[V4+ Styles]\n");
    s.push_str("Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n");
    let _ = writeln!(
        s,
        "Style: Default,{},{},{},{},{},{},{},0,0,0,100,100,0,0,{},{},{},{},60,60,{},1\n",
        o.font, o.font_size, st.primary, st.secondary, st.outline, st.back,
        st.bold, st.border_style, st.outline_w, st.shadow, align, margin_v
    );
    s.push_str("[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n");

    for cap in captions {
        let start = cap.start - o.time_offset;
        let end = cap.end - o.time_offset;
        if end <= 0.0 {
            continue;
        }
        let text = match o.style {
            Style::Karaoke => {
                // \kN = wipe duration in centiseconds; silence gaps are shown as idle.
                let mut t = String::new();
                let mut cursor = cap.start;
                for w in &cap.words {
                    let gap = (w.start - cursor).max(0.0);
                    if gap > 0.0 {
                        let _ = write!(t, "{{\\k{}}}", (gap * 100.0).round() as u64);
                    }
                    let dur = ((w.end - w.start) * 100.0).round().max(1.0) as u64;
                    let _ = write!(t, "{{\\k{}}}{} ", dur, ass_escape(&w.text));
                    cursor = w.end;
                }
                t.trim_end().to_string()
            }
            Style::Pop => {
                let body = join_words(&cap.words);
                format!("{{\\fscx115\\fscy115\\t(0,120,\\fscx100\\fscy100)}}{body}")
            }
            Style::Classic => join_words(&cap.words),
        };
        let _ = writeln!(
            s,
            "Dialogue: 0,{},{},Default,,0,0,0,,{}",
            ass_time(start.max(0.0)),
            ass_time(end),
            text
        );
    }
    s
}

fn join_words(words: &[Word]) -> String {
    words.iter().map(|w| ass_escape(&w.text)).collect::<Vec<_>>().join(" ")
}

pub fn build_srt(captions: &[Caption], time_offset: f64) -> String {
    let mut out = String::new();
    let mut idx = 1;
    for cap in captions {
        let end = cap.end - time_offset;
        if end <= 0.0 {
            continue;
        }
        let start = (cap.start - time_offset).max(0.0);
        let text = cap.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
        let _ = writeln!(out, "{idx}\n{} --> {}\n{text}\n", srt_time(start), srt_time(end));
        idx += 1;
    }
    out
}

// ---------------------------------------------------------------------------
// ffmpeg
// ---------------------------------------------------------------------------

/// Path to a bundled ffmpeg/ffprobe if present (`ffmpeg\bin\` next to the exe,
/// or next to the exe itself), otherwise just the name, resolved through PATH.
pub fn tool_path(name: &str) -> PathBuf {
    let exe_name = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
        for candidate in [dir.join("ffmpeg").join("bin").join(&exe_name), dir.join(&exe_name)] {
            if candidate.exists() {
                return candidate;
            }
        }
    }
    PathBuf::from(name)
}

fn check_tool(name: &str) -> Result<()> {
    let flag = if name.starts_with("python") { "--version" } else { "-version" };
    let ok = Command::new(tool_path(name))
        .arg(flag)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        bail!("`{name}` not found in PATH");
    }
    Ok(())
}

fn probe_size(video: &Path) -> Result<(u32, u32)> {
    let out = Command::new(tool_path("ffprobe"))
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height", "-of", "csv=p=0:s=x"])
        .arg(video)
        .output()
        .context("running ffprobe")?;
    if !out.status.success() {
        bail!("ffprobe failed on {}", video.display());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.trim().split('x');
    let w: u32 = parts.next().context("no width")?.parse()?;
    let h: u32 = parts.next().context("no height")?.parse()?;
    Ok((w, h))
}

/// Escape a path for use inside ffmpeg's filter graph (`ass='...'`).
fn filter_path(p: &Path) -> String {
    p.to_string_lossy()
        .replace('\\', "/")
        .replace(':', "\\:")
        .replace('\'', "\\'")
}

pub struct RenderOpts<'a> {
    pub vertical: bool,
    pub out_w: u32,
    pub out_h: u32,
    pub start: Option<f64>,
    pub end: Option<f64>,
    pub crf: u8,
    pub preset: &'a str,
}

fn render(video: &Path, ass: Option<&Path>, output: &Path, o: &RenderOpts) -> Result<()> {
    let mut vf = Vec::new();
    if o.vertical {
        vf.push(format!("crop=ih*9/16:ih:(iw-ih*9/16)/2:0,scale={}:{}", o.out_w, o.out_h));
    } else {
        vf.push(format!(
            "scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2",
            w = o.out_w,
            h = o.out_h
        ));
    }
    if let Some(ass) = ass {
        vf.push(format!("ass='{}'", filter_path(ass)));
    }

    let mut cmd = Command::new(tool_path("ffmpeg"));
    cmd.args(["-y", "-hide_banner", "-loglevel", "error"]);
    if let Some(s) = o.start {
        cmd.arg("-ss").arg(format!("{s:.3}"));
    }
    cmd.arg("-i").arg(video);
    if let Some(e) = o.end {
        let dur = e - o.start.unwrap_or(0.0);
        if dur <= 0.0 {
            bail!("--end must be greater than --start");
        }
        cmd.arg("-t").arg(format!("{dur:.3}"));
    }
    cmd.args(["-vf", &vf.join(",")])
        .args(["-c:v", "libx264", "-preset", o.preset, "-crf", &o.crf.to_string()])
        .args(["-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "160k", "-movflags", "+faststart"])
        .arg(output);

    let status = cmd.status().context("running ffmpeg")?;
    if !status.success() {
        bail!("ffmpeg exited with {status}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// main
// ---------------------------------------------------------------------------

fn run(cli: Cli) -> Result<()> {
    if cli.serve {
        // Missing tools are reported as warnings: the UI still opens and
        // shows the problem when a job is started.
        for tool in ["ffmpeg", "ffprobe"] {
            if check_tool(tool).is_err() {
                eprintln!("UWAGA: nie znaleziono `{tool}` w PATH — zainstaluj je, bo bez tego przetwarzanie nie zadziała.");
            }
        }
        let (py_prog, py_args) = web::python_command();
        let py_ok = Command::new(&py_prog)
            .args(&py_args)
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !py_ok {
            eprintln!("UWAGA: nie znaleziono Pythona 3 — zainstaluj go z python.org (zaznacz „Add to PATH”) i `pip install faster-whisper`, albo ustaw CLIPCAPS_PYTHON.");
        } else {
            eprintln!("Python: {}", py_prog.display());
        }
        return web::serve(&cli.addr, cli.jobs_dir.clone());
    }
    let input = cli.input.clone().context("podaj plik wideo (albo użyj --serve)")?;
    let words_file = cli.words.clone().context("podaj plik ze słowami: -w words.json")?;
    if !input.exists() {
        bail!("input not found: {}", input.display());
    }
    check_tool("ffmpeg")?;
    check_tool("ffprobe")?;

    let raw = fs::read_to_string(&words_file)
        .with_context(|| format!("reading {}", words_file.display()))?;
    let mut words: Vec<Word> = serde_json::from_str(&raw).context("parsing words JSON")?;
    words.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal));

    // Keep only words inside the requested range, then shift to clip time.
    let offset = cli.start.unwrap_or(0.0);
    if cli.start.is_some() || cli.end.is_some() {
        let lo = cli.start.unwrap_or(0.0);
        let hi = cli.end.unwrap_or(f64::INFINITY);
        words.retain(|w| w.end > lo && w.start < hi);
    }
    if words.is_empty() {
        bail!("no words in the selected range");
    }

    let captions = group_captions(
        &words,
        &GroupOpts { max_words: cli.max_words, max_chars: cli.max_chars, max_duration: 2.5, pause_break: 0.6 },
    );
    eprintln!("[captions] {} words -> {} caption lines", words.len(), captions.len());

    let output = cli
        .output
        .clone()
        .unwrap_or_else(|| input.with_file_name(format!(
            "{}_captioned.mp4",
            input.file_stem().and_then(|s| s.to_str()).unwrap_or("out")
        )));

    if cli.srt || cli.srt_only {
        let p = output.with_extension("srt");
        fs::write(&p, build_srt(&captions, offset))?;
        eprintln!("[srt] {}", p.display());
    }
    if cli.srt_only {
        return Ok(());
    }

    let (out_w, out_h) = match &cli.size {
        Some(s) => {
            let lower = s.to_lowercase();
            let (w, h) = lower.split_once('x').context("--size must be WxH")?;
            (w.parse()?, h.parse()?)
        }
        None if cli.vertical => (1080, 1920),
        None => probe_size(&input)?,
    };
    let font_size = cli.font_size.unwrap_or(((out_h as f64) * 0.045).max(24.0) as u32);

    let ass_text = build_ass(
        &captions,
        &AssOpts {
            style: cli.style,
            width: out_w,
            height: out_h,
            font: &cli.font,
            font_size,
            position: cli.position,
            time_offset: offset,
        },
    );

    let ass_path = if cli.keep_ass {
        output.with_extension("ass")
    } else {
        std::env::temp_dir().join(format!("clipcaps_{}.ass", std::process::id()))
    };
    let captions_on = !cli.no_captions;
    if captions_on {
        fs::write(&ass_path, ass_text)?;
    }

    let result = render(
        &input,
        if captions_on { Some(ass_path.as_path()) } else { None },
        &output,
        &RenderOpts {
            vertical: cli.vertical,
            out_w,
            out_h,
            start: cli.start,
            end: cli.end,
            crf: cli.crf,
            preset: &cli.preset,
        },
    );
    if captions_on && !cli.keep_ass {
        let _ = fs::remove_file(&ass_path);
    }
    result?;

    eprintln!("[done] {}", output.display());
    Ok(())
}

fn main() {
    if let Err(e) = run(Cli::parse()) {
        eprintln!("error: {e:#}");
        // Keep the console open when the exe was double-clicked on Windows,
        // so the message can be read.
        if cfg!(windows) {
            eprintln!("\nNaciśnij Enter, aby zamknąć...");
            let mut line = String::new();
            let _ = std::io::stdin().read_line(&mut line);
        }
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(t: &str, s: f64, e: f64) -> Word {
        Word { text: t.into(), start: s, end: e }
    }

    fn opts() -> GroupOpts {
        GroupOpts { max_words: 4, max_chars: 28, max_duration: 2.5, pause_break: 0.6 }
    }

    #[test]
    fn breaks_on_sentence_end_and_pause() {
        let words = vec![
            w("Witaj", 0.0, 0.4), w("w", 0.4, 0.5), w("klonie.", 0.5, 1.0),
            w("Ten", 2.0, 2.2), // pause > 0.6s after "klonie."
        ];
        let caps = group_captions(&words, &opts());
        assert_eq!(caps.len(), 2);
        assert_eq!(caps[0].words.len(), 3);
        assert_eq!(caps[1].words[0].text, "Ten");
    }

    #[test]
    fn respects_max_words() {
        let words: Vec<Word> = (0..9).map(|i| w("a", i as f64 * 0.2, i as f64 * 0.2 + 0.15)).collect();
        let caps = group_captions(&words, &opts());
        assert!(caps.iter().all(|c| c.words.len() <= 4));
        assert_eq!(caps.iter().map(|c| c.words.len()).sum::<usize>(), 9);
    }

    #[test]
    fn ass_karaoke_has_wipe_tags() {
        let caps = group_captions(&[w("Hej", 0.0, 0.5), w("tam", 0.6, 1.0)], &opts());
        let ass = build_ass(&caps, &AssOpts {
            style: Style::Karaoke, width: 1080, height: 1920, font: "Arial",
            font_size: 86, position: Position::Bottom, time_offset: 0.0,
        });
        assert!(ass.contains("{\\k50}Hej"));
        assert!(ass.contains("{\\k10}{\\k40}tam") || ass.contains("{\\k10}tam"));
        assert!(ass.contains("Dialogue: 0,0:00:00.00,0:00:01.00,Default"));
    }

    #[test]
    fn time_formats() {
        assert_eq!(ass_time(3723.456), "1:02:03.46");
        assert_eq!(srt_time(3723.456), "01:02:03,456");
    }

    #[test]
    fn braces_are_escaped() {
        assert_eq!(ass_escape("{x}\\y"), "(x)\\\\y");
    }
}
