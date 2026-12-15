//! `poxiterminal-hook claude-statusline --dir <dir> [--lang en]` — el comando de statusline de
//! Claude Code que instala PoxiTerminal.
//!
//! Claude lo ejecuta tras cada respuesta con el JSON de estado por stdin y muestra lo que imprima
//! por stdout. Este helper hace tres cosas, todas sin depender de que PoxiTerminal esté abierto:
//!
//! 1. Guarda el payload crudo en `<dir>/statusline/<session_id>.json` (escritura atómica). La app
//!    lo lee para la tarjeta de cuota del centro de control de IA.
//! 2. Ejecuta la statusline anterior del usuario si hay una guardada en `<dir>/chain.txt` (Claude
//!    solo admite un comando), pasándole el mismo payload.
//! 3. Imprime su propia línea (modelo y % de cuota de 5 h y semanal de esa conversación), seguida
//!    de la salida de la statusline encadenada.
//!
//! El crate es `std` puro: los pocos campos que hacen falta se sacan con [`field`], sin parsear el
//! JSON entero.
//!
//! Igual que el resto del helper: nunca falla hacia Claude (siempre sale con 0) y está acotado en
//! tiempo.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const MAX_PAYLOAD_BYTES: usize = 1 << 20;
const MAX_CHAIN_OUTPUT_BYTES: u64 = 64 * 1024;
const MAX_LINE_CHARS: usize = 300;
const TOTAL_TIMEOUT: Duration = Duration::from_secs(4);
const CHAIN_TIMEOUT: Duration = Duration::from_millis(2500);

/// Intérpretes con los que se puede ejecutar la statusline encadenada, por orden de preferencia.
/// Claude Code ejecuta los comandos con bash (Git Bash en Windows), así que el comando previo suele
/// estar escrito para él.
///
/// En Windows NUNCA se prueba `bash` a secas: resuelve a `System32\bash.exe`, el lanzador de WSL, que
/// ejecutaría el comando dentro de Linux (otro `OSTYPE`, otras rutas) y además tarda en arrancar.
fn shells() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut list = Vec::new();
        // La misma variable que usa Claude Code para localizar Git Bash.
        if let Some(path) = std::env::var_os("CLAUDE_CODE_GIT_BASH_PATH").filter(|p| !p.is_empty()) {
            list.push(PathBuf::from(path));
        }
        for (variable, subdir) in
            [("ProgramFiles", ""), ("ProgramFiles(x86)", ""), ("LOCALAPPDATA", "Programs")]
        {
            if let Some(base) = std::env::var_os(variable) {
                list.push(PathBuf::from(base).join(subdir).join("Git").join("bin").join("bash.exe"));
            }
        }
        list.push(PathBuf::from("sh")); // por si Git\usr\bin está en el PATH
        list
    }
    #[cfg(not(windows))]
    {
        vec![PathBuf::from("sh"), PathBuf::from("bash")]
    }
}

/// Punto de entrada: `args` son los argumentos tras `claude-statusline`.
pub fn run(args: &[String]) {
    let dir = dir_arg(args);
    let english = args.windows(2).any(|pair| pair[0] == "--lang" && pair[1] == "en");
    let (done, finished) = mpsc::sync_channel::<String>(1);
    let spawned = std::thread::Builder::new()
        .name("hook-statusline".into())
        .spawn(move || {
            let output = std::panic::catch_unwind(|| produce(dir.as_deref(), english)).unwrap_or_default();
            let _ = done.send(output);
        })
        .is_ok();
    if spawned && let Ok(output) = finished.recv_timeout(TOTAL_TIMEOUT) && !output.is_empty() {
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(output.as_bytes());
        let _ = stdout.flush();
    }
}

fn dir_arg(args: &[String]) -> Option<PathBuf> {
    let at = args.iter().position(|arg| arg == "--dir")?;
    args.get(at + 1).filter(|value| !value.is_empty()).map(PathBuf::from)
}

fn produce(dir: Option<&Path>, english: bool) -> String {
    let payload = read_bounded(std::io::stdin().lock()).unwrap_or_default();
    let Some(dir) = dir else { return String::new() };
    let text = std::str::from_utf8(&payload).unwrap_or_default();

    if let Some(session) = session_id(text) {
        let _ = write_atomic(&dir.join("statusline").join(format!("{session}.json")), &payload);
    }

    let chained = std::fs::read_to_string(dir.join("chain.txt"))
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|command| !command.is_empty())
        .and_then(|command| run_chain(&command, &payload));
    let ultracode = top_string(text, "transcript_path")
        .map(|path| path.replace("\\\\", "\\"))
        .is_some_and(|path| ultracode_on(Path::new(&path)));
    let line = quota_line(text, unix_now(), english, ultracode, crate::localtime::local);
    compose(Some(&line), chained.as_deref())
}

/// Valor de una clave de texto del nivel superior del payload (`"transcript_path":"…"`).
fn top_string<'a>(payload: &'a str, key: &str) -> Option<&'a str> {
    let at = payload.find(&format!("\"{key}\""))? + key.len() + 2;
    let value = payload[at..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let mut escaped = false;
    for (index, c) in value.char_indices() {
        match c {
            '\\' if !escaped => escaped = true,
            '"' if !escaped => return Some(&value[..index]),
            _ => escaped = false,
        }
    }
    None
}

/// Lo último que se lee de un transcript muy largo: el marcador de ultracode más reciente está al
/// final casi siempre (Claude lo repite al activarse y al cambiar de contexto).
const MAX_TRANSCRIPT_SCAN: u64 = 64 << 20;

/// ¿Está ultracode activo en esa conversación? Claude no lo pone en el payload; en el transcript
/// deja un adjunto `ultra_effort_enter` al activarlo y `ultra_effort_exit` al quitarlo.
fn ultracode_on(transcript: &Path) -> bool {
    use std::io::{Seek, SeekFrom};
    if transcript.extension().is_none_or(|ext| ext != "jsonl") {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(transcript) else { return false };
    let size = file.metadata().map_or(0, |meta| meta.len());
    if size > MAX_TRANSCRIPT_SCAN {
        let _ = file.seek(SeekFrom::Start(size - MAX_TRANSCRIPT_SCAN));
    }
    let mut bytes = Vec::new();
    if file.take(MAX_TRANSCRIPT_SCAN).read_to_end(&mut bytes).is_err() {
        return false;
    }
    let last = |needle: &[u8]| bytes.windows(needle.len()).rposition(|window| window == needle);
    match (last(b"\"ultra_effort_enter\""), last(b"\"ultra_effort_exit\"")) {
        (Some(enter), Some(exit)) => enter > exit,
        (Some(_), None) => true,
        _ => false,
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

/// Valor crudo (sin comillas si es cadena) de la primera clave `key` que aparezca tras la clave
/// `parent`, sin salir del objeto de `parent`. Basta para el payload de Claude, que es plano en esos
/// tramos (`"model":{"id":…,"display_name":…}`, `"five_hour":{"used_percentage":…}`).
fn field<'a>(payload: &'a str, parent: &str, key: &str) -> Option<&'a str> {
    let start = payload.find(&format!("\"{parent}\""))?;
    let object = &payload[start..];
    let object = &object[..object.find('}').unwrap_or(object.len())];
    let at = object.find(&format!("\"{key}\""))? + key.len() + 2;
    let value = object[at..].trim_start().strip_prefix(':')?.trim_start();
    if let Some(quoted) = value.strip_prefix('"') {
        return quoted.find('"').map(|end| &quoted[..end]);
    }
    let end = value.find([',', '}', ' ', '\n', '\r']).unwrap_or(value.len());
    Some(value[..end].trim()).filter(|raw| !raw.is_empty() && *raw != "null")
}

/// `2h 10m`, `3d 4h` o `25m` hasta `resets_at` (segundos Unix).
fn countdown(resets_at: i64, now: i64) -> Option<String> {
    let left = resets_at - now;
    if left <= 0 {
        return None;
    }
    let (days, hours, minutes) = (left / 86_400, left % 86_400 / 3600, left % 3600 / 60);
    Some(if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{}m", minutes.max(1))
    })
}

/// Cuándo se reinicia, en hora local: `hoy 18:30`, `mañana 02:00` o `lun 10:00`. Sin hora local
/// (no debería pasar) queda la cuenta atrás.
fn reset_label(
    resets_at: i64,
    now: i64,
    english: bool,
    local: impl Fn(i64) -> Option<crate::localtime::Local>,
) -> Option<String> {
    if resets_at <= now {
        return None;
    }
    let (Some(at), Some(today), Some(tomorrow)) = (local(resets_at), local(now), local(now + 86_400))
    else {
        return countdown(resets_at, now);
    };
    const DAYS_ES: [&str; 7] = ["dom", "lun", "mar", "mié", "jue", "vie", "sáb"];
    const DAYS_EN: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let day = if at.date() == today.date() {
        if english { "today" } else { "hoy" }
    } else if at.date() == tomorrow.date() {
        if english { "tomorrow" } else { "mañana" }
    } else if english {
        DAYS_EN[at.weekday as usize % 7]
    } else {
        DAYS_ES[at.weekday as usize % 7]
    };
    Some(format!("{day} {:02}:{:02}", at.hour, at.minute))
}

/// `5h 21% (hoy 18:30)` con el % en verde, amarillo o rojo según lo gastado.
fn window_text(
    payload: &str,
    window: &str,
    label: &str,
    now: i64,
    english: bool,
    local: &impl Fn(i64) -> Option<crate::localtime::Local>,
) -> Option<String> {
    let used: f64 = field(payload, window, "used_percentage")?.parse().ok()?;
    let used = used.round().clamp(0.0, 100.0) as u8;
    let color = match used {
        0..50 => "32",
        50..80 => "33",
        _ => "31",
    };
    let reset = field(payload, window, "resets_at")
        .and_then(|raw| raw.parse::<f64>().ok())
        .and_then(|at| reset_label(at as i64, now, english, local))
        .map(|left| format!(" \x1b[2m({left})\x1b[0m"))
        .unwrap_or_default();
    Some(format!("\x1b[2m{label}\x1b[0m \x1b[{color}m{used}%\x1b[0m{reset}"))
}

/// Nivel de esfuerzo de Claude (`effort.level`) en el idioma de la interfaz.
fn effort_text(level: &str, english: bool) -> String {
    let name = match (level, english) {
        (_, true) => level,
        ("low", _) => "bajo",
        ("medium", _) => "medio",
        ("high", _) => "alto",
        ("xhigh", _) => "muy alto",
        ("max", _) => "máximo",
        _ => level,
    };
    let label = if english { "effort" } else { "esfuerzo" };
    format!("\x1b[2m{label}\x1b[0m {name}")
}

/// `Opus 5.5 · esfuerzo alto · ultracode · 5h 21% (hoy 18:30) · semana 18% (lun 10:00)`. Vacía si
/// el payload no trae nada útil.
pub fn quota_line(
    payload: &str,
    now: i64,
    english: bool,
    ultracode: bool,
    local: impl Fn(i64) -> Option<crate::localtime::Local>,
) -> String {
    let model = field(payload, "model", "display_name")
        .or_else(|| field(payload, "model", "id"))
        .map(|name| format!("\x1b[1m{name}\x1b[0m"));
    let effort = field(payload, "effort", "level").map(|level| effort_text(level, english));
    let ultracode = ultracode.then(|| "\x1b[35multracode\x1b[0m".to_owned());
    let week = if english { "week" } else { "semana" };
    [
        model,
        effort,
        ultracode,
        window_text(payload, "five_hour", "5h", now, english, &local),
        window_text(payload, "seven_day", week, now, english, &local),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" \x1b[2m·\x1b[0m ")
}

fn read_bounded(mut reader: impl Read) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(4096);
    reader.by_ref().take((MAX_PAYLOAD_BYTES + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_PAYLOAD_BYTES {
        std::io::copy(&mut reader, &mut std::io::sink())?;
        bytes.clear();
    }
    Ok(bytes)
}

/// Extrae `session_id` sin parsear JSON. Solo se aceptan ids "seguros" porque el valor acaba siendo
/// un nombre de archivo: letras, dígitos, `-` y `_`, de 1 a 64 caracteres.
pub fn session_id(payload: &str) -> Option<String> {
    let key = payload.find("\"session_id\"")?;
    let rest = payload[key + "\"session_id\"".len()..].trim_start().strip_prefix(':')?;
    let value = rest.trim_start().strip_prefix('"')?;
    let id = &value[..value.find('"')?];
    let valid = !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    valid.then(|| id.to_owned())
}

/// Primera línea de la nuestra (recortada) y a continuación la salida encadenada.
pub fn compose(line: Option<&str>, chained: Option<&str>) -> String {
    let own: String = line
        .and_then(|text| text.trim_start_matches('\u{feff}').lines().next())
        .map(|first| first.trim().chars().take(MAX_LINE_CHARS).collect())
        .unwrap_or_default();
    let chained = chained.map(str::trim_end).filter(|text| !text.is_empty());
    match (own.is_empty(), chained) {
        (true, None) => String::new(),
        (false, None) => format!("{own}\n"),
        (true, Some(other)) => format!("{other}\n"),
        (false, Some(other)) => format!("{own}\n{other}\n"),
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Prueba los intérpretes en orden y se queda con el primero que arranca. Si ese agota el tiempo,
/// no se prueba otro: dejaría un segundo proceso vivo que nadie llegaría a matar.
fn run_chain(command: &str, payload: &[u8]) -> Option<String> {
    for shell in shells() {
        match run_chain_with(&shell, command, payload) {
            Err(Unavailable) => continue,
            Ok(output) => return output,
        }
    }
    None
}

/// El intérprete no existe o no pudo arrancar.
struct Unavailable;

fn run_chain_with(
    shell: &Path,
    command: &str,
    payload: &[u8],
) -> Result<Option<String>, Unavailable> {
    let mut cmd = Command::new(shell);
    cmd.arg("-c").arg(command).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: sin parpadeo de consola
    }
    let mut child = cmd.spawn().map_err(|_| Unavailable)?;

    if let Some(mut stdin) = child.stdin.take() {
        let data = payload.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        });
    }
    let Some(mut stdout) = child.stdout.take() else {
        kill_tree(&mut child);
        return Ok(None);
    };
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = (&mut stdout).take(MAX_CHAIN_OUTPUT_BYTES).read_to_end(&mut buffer);
        let _ = sender.send(buffer);
    });
    match receiver.recv_timeout(CHAIN_TIMEOUT) {
        Ok(buffer) => {
            let _ = child.wait();
            Ok(Some(String::from_utf8_lossy(&buffer).into_owned()))
        },
        Err(_) => {
            kill_tree(&mut child);
            Ok(None)
        },
    }
}

/// Mata al hijo y a sus descendientes. En Windows el hijo hereda nuestro stdout, así que un nieto
/// vivo (`sleep` bajo `sh -c`) mantendría abierta la tubería de Claude hasta que termine solo.
fn kill_tree(child: &mut std::process::Child) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &child.id().to_string()])
            .creation_flags(0x0800_0000)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_id_is_extracted_without_parsing_json() {
        let payload = r#"{"cwd":"x","session_id":"3546799b-9121-489b-927e-77c5c2368ad6","model":{}}"#;
        assert_eq!(session_id(payload).as_deref(), Some("3546799b-9121-489b-927e-77c5c2368ad6"));
        assert_eq!(session_id(r#"{"session_id" :  "abc_1"}"#).as_deref(), Some("abc_1"));
        assert_eq!(session_id(r#"{"otro":1}"#), None);
        assert_eq!(session_id(r#"{"session_id":null}"#), None);
    }

    #[test]
    fn unsafe_session_ids_never_become_file_names() {
        for hostile in [r#"..\\..\\x"#, "a/b", "a b", "con.punto", "", &"a".repeat(65)] {
            let payload = format!(r#"{{"session_id":"{hostile}"}}"#);
            assert_eq!(session_id(&payload), None, "{hostile:?}");
        }
    }

    const PAYLOAD: &str = r#"{"session_id":"s","transcript_path":"C:\\Users\\x\\a.jsonl","model":{"id":"claude-opus-5-5","display_name":"Opus 5.5"},
        "effort":{"level":"high"},"workspace":{"current_dir":"C:/x"},"rate_limits":{"five_hour":{"used_percentage":21.4,"resets_at":1000},
        "seven_day":{"used_percentage":85,"resets_at":"400000"}}}"#;

    /// Reloj de prueba en UTC, con el 1 de enero de 1970 en jueves.
    fn utc(unix: i64) -> Option<crate::localtime::Local> {
        let days = unix.div_euclid(86_400);
        let secs = unix.rem_euclid(86_400);
        Some(crate::localtime::Local {
            year: 1970,
            month: 1,
            day: 1 + days as u32,
            weekday: ((days + 4).rem_euclid(7)) as u32,
            hour: (secs / 3600) as u32,
            minute: (secs % 3600 / 60) as u32,
        })
    }

    fn plain(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                chars.by_ref().find(|c| *c == 'm');
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn quota_line_shows_model_effort_ultracode_and_reset_days() {
        // now = jueves 00:00; 5h se reinicia hoy 00:16; la semana, el lunes (día 4) 15:06.
        assert_eq!(
            plain(&quota_line(PAYLOAD, 0, false, true, utc)),
            "Opus 5.5 · esfuerzo alto · ultracode · 5h 21% (hoy 00:16) · semana 85% (lun 15:06)"
        );
        assert_eq!(
            plain(&quota_line(PAYLOAD, 300_000, true, false, utc)),
            "Opus 5.5 · effort high · 5h 21% · week 85% (tomorrow 15:06)"
        );
        assert!(quota_line(PAYLOAD, 0, false, false, utc).contains("\x1b[31m85%"), "85 % en rojo");
    }

    #[test]
    fn quota_line_degrades_gracefully() {
        assert_eq!(quota_line("{}", 0, false, false, utc), "");
        assert_eq!(quota_line("no es json", 0, false, false, utc), "");
        let only_model = r#"{"model":{"id":"claude-sonnet-5-5"},"rate_limits":null}"#;
        assert_eq!(plain(&quota_line(only_model, 0, false, false, utc)), "claude-sonnet-5-5");
        let no_reset = r#"{"rate_limits":{"five_hour":{"used_percentage":3,"resets_at":null}}}"#;
        assert_eq!(plain(&quota_line(no_reset, 0, false, false, utc)), "5h 3%");
        // Sin hora local: cuenta atrás.
        assert_eq!(reset_label(7200, 0, false, |_| None).as_deref(), Some("2h 0m"));
    }

    #[test]
    fn transcript_path_is_unescaped_and_ultracode_follows_the_last_marker() {
        assert_eq!(top_string(PAYLOAD, "transcript_path"), Some(r"C:\\Users\\x\\a.jsonl"));
        let dir = std::env::temp_dir().join(format!("ultracode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("t.jsonl");
        let write = |text: &str| std::fs::write(&file, text).unwrap();
        write(r#"{"attachment":{"type":"ultra_effort_enter"}}"#);
        assert!(ultracode_on(&file));
        write(r#"{"attachment":{"type":"ultra_effort_enter"}}{"attachment":{"type":"ultra_effort_exit"}}"#);
        assert!(!ultracode_on(&file));
        write("nada");
        assert!(!ultracode_on(&file));
        assert!(!ultracode_on(&dir.join("t.txt")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn countdown_formats_days_hours_and_minutes() {
        assert_eq!(countdown(100, 200), None);
        assert_eq!(countdown(30, 0).as_deref(), Some("1m"));
        assert_eq!(countdown(3 * 86_400 + 4 * 3600, 0).as_deref(), Some("3d 4h"));
    }

    #[test]
    fn compose_prints_own_line_then_chained_output() {
        assert_eq!(compose(Some("Pool 1/2\n"), None), "Pool 1/2\n");
        assert_eq!(compose(Some("Pool\nsegunda"), Some("otra\n\n")), "Pool\notra\n");
        assert_eq!(compose(None, Some("solo cadena")), "solo cadena\n");
        assert_eq!(compose(Some("  \n"), None), "");
        assert_eq!(compose(None, None), "");
        assert_eq!(compose(Some("\u{feff}con bom"), None), "con bom\n");
        assert_eq!(compose(Some(&"x".repeat(1000)), None).chars().count(), MAX_LINE_CHARS + 1);
    }

    #[test]
    fn payload_is_saved_atomically_per_session_and_nothing_leaks_out_of_the_dir() {
        let dir = std::env::temp_dir().join(format!("pool-hook-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let payload = br#"{"session_id":"s-1","rate_limits":{"five_hour":{"used_percentage":21}}}"#;
        let out = {
            let path = dir.join("statusline").join("s-1.json");
            write_atomic(&path, payload).unwrap();
            std::fs::read(&path).unwrap()
        };
        assert_eq!(out, payload);
        let leftovers = std::fs::read_dir(dir.join("statusline")).unwrap().count();
        assert_eq!(leftovers, 1, "no debe quedar el temporal");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_stdin_is_discarded_not_truncated() {
        let big = vec![b'x'; MAX_PAYLOAD_BYTES * 2];
        assert!(read_bounded(&big[..]).unwrap().is_empty());
        assert_eq!(read_bounded(&b"{}"[..]).unwrap(), b"{}");
    }

    #[test]
    fn dir_argument_is_required_and_must_not_be_empty() {
        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(dir_arg(&args(&["--dir", "C:/datos/pool"])), Some(PathBuf::from("C:/datos/pool")));
        assert_eq!(dir_arg(&args(&["--dir"])), None);
        assert_eq!(dir_arg(&args(&["--dir", ""])), None);
        assert_eq!(dir_arg(&args(&[])), None);
    }

    #[test]
    fn chained_command_receives_the_payload_and_its_output_is_captured() {
        // Solo si hay un `sh` utilizable (Git Bash en Windows, cualquiera en Unix).
        let Some(out) = run_chain("cat", b"hola payload") else { return };
        assert_eq!(out, "hola payload");
    }

    /// En Windows `bash` a secas es el lanzador de WSL: ejecutaría la statusline del usuario en Linux.
    #[cfg(windows)]
    #[test]
    fn windows_never_falls_back_to_the_wsl_bash_launcher() {
        assert!(shells().iter().all(|shell| shell != Path::new("bash")));
    }

    #[test]
    fn a_hung_chained_command_is_killed_instead_of_blocking_claude() {
        let started = std::time::Instant::now();
        let out = run_chain("sleep 30", b"");
        assert!(started.elapsed() < Duration::from_secs(8));
        assert!(out.is_none() || out.as_deref() == Some(""));
    }
}
