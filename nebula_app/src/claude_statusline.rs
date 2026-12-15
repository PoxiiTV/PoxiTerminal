//! Statusline de Claude Code (`statusLine` en `~/.claude/settings.json`): el helper
//! `poxiterminal-hook claude-statusline` muestra en cada conversación el modelo y el % de cuota de
//! 5 h y semanal, y guarda el payload para la tarjeta «Cuota de Claude» del centro de control de IA.
//!
//! Claude solo admite un comando de statusline. Si el usuario ya tiene uno (p. ej. Orca), se guarda
//! en `<dir>/chain.txt` y nuestro helper lo ejecuta con el mismo payload; al desactivarla se
//! restaura exactamente el original. Nunca se toca nada más del archivo.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

const CHAIN_FILE: &str = "chain.txt";
const ORIGINAL_FILE: &str = "statusline-original.json";

/// ¿Es un comando de statusline instalado por nosotros?
pub fn is_ours(command: &str) -> bool {
    command.contains("poxiterminal-hook") && command.contains("claude-statusline")
}

fn quote(arg: &str) -> String {
    if arg.chars().all(|c| c.is_ascii_alphanumeric() || "/._-:~".contains(c)) {
        arg.to_owned()
    } else {
        format!("\"{arg}\"")
    }
}

/// `<helper> claude-statusline --dir <dir> [--lang en]`; barras normales para que sirva en
/// cualquier shell.
pub fn our_command(helper: &str, dir: &Path, english: bool) -> String {
    let dir = dir.to_string_lossy().replace('\\', "/");
    let lang = if english { " --lang en" } else { "" };
    format!("{} claude-statusline --dir {}{lang}", quote(helper), quote(&dir))
}

#[derive(Debug, PartialEq)]
pub struct Outcome {
    pub changed: bool,
    /// La statusline anterior de otra herramienta, si la había y la hemos desplazado.
    pub displaced: Option<Value>,
}

/// Cirugía JSON pura. `None` si la raíz no es un objeto (formato inesperado: no se toca).
pub fn enable_into(root: &mut Value, ours: &str) -> Option<Outcome> {
    let object = root.as_object_mut()?;
    let current = object.get("statusLine").cloned();
    if let Some(existing) =
        current.as_ref().and_then(|c| c["command"].as_str()).filter(|c| is_ours(c))
    {
        if existing == ours {
            return Some(Outcome { changed: false, displaced: None });
        }
        // Es nuestra pero apunta a otra ruta (la app se movió): se actualiza en sitio.
        object.get_mut("statusLine")?["command"] = json!(ours);
        return Some(Outcome { changed: true, displaced: None });
    }
    let mut entry = json!({ "type": "command", "command": ours });
    if let Some(padding) = current.as_ref().and_then(|c| c.get("padding")) {
        entry["padding"] = padding.clone();
    }
    object.insert("statusLine".into(), entry);
    Some(Outcome { changed: true, displaced: current })
}

/// Quita nuestra statusline y restaura `original` (o borra la clave si no había). `false` si la que
/// hay no es nuestra: no se toca.
pub fn disable_from(root: &mut Value, original: Option<Value>) -> bool {
    let Some(object) = root.as_object_mut() else { return false };
    let ours =
        object.get("statusLine").and_then(|status| status["command"].as_str()).is_some_and(is_ours);
    if !ours {
        return false;
    }
    match original {
        Some(previous) => {
            object.insert("statusLine".into(), previous);
        },
        None => {
            object.shift_remove("statusLine");
        },
    }
    true
}

/// Carpeta de trabajo: payloads por sesión, cadena y statusline original.
pub fn dir() -> PathBuf {
    crate::platform::dirs::data_dir().join("claude-statusline")
}

/// Los payloads más viejos que esto se borran: ya no dicen nada de la cuota actual.
const KEEP_PAYLOADS: Duration = Duration::from_secs(7 * 24 * 3600);

/// [`sync`] con el ajuste `claude_statusline` y el idioma guardados.
pub fn sync_from_settings() {
    let runtime = nebula_settings::RuntimeSettings::load();
    let english = crate::i18n::LanguagePreference::from(runtime.language).resolved()
        == crate::i18n::UiLanguage::EnUs;
    sync(runtime.claude_statusline, english);
}

/// Pone la statusline de Claude como pide el ajuste (en segundo plano: toca archivos de otro
/// programa). Antes migra lo que dejó el módulo Pool de la 0.4.x. Si Claude Code no está instalado
/// no se crea nada.
pub fn sync(enabled: bool, english: bool) {
    let spawned = std::thread::Builder::new().name("claude-statusline".into()).spawn(move || {
        let dir = dir();
        if migrate_from_pool(&crate::platform::dirs::data_dir().join("pool"), &dir) {
            let _ = crate::ssh_credentials::delete_generic_secret("PoxiTerminal/Pool/token");
        }
        prune_payloads(&dir.join("statusline"), KEEP_PAYLOADS);
        let Some(claude) = crate::ai_hook::claude_config_dir().filter(|dir| dir.exists()) else {
            return;
        };
        let helper = crate::ai_hook::helper_command();
        if let Err(error) =
            apply_at(&claude.join("settings.json"), &dir, enabled, english, helper.as_deref())
        {
            log::warn!("statusline de Claude: {error}");
        }
    });
    if let Err(error) = spawned {
        log::warn!("statusline de Claude: no se pudo lanzar el hilo: {error}");
    }
}

/// La 0.4.x guardaba la cadena en `<datos>/pool` (y el token de Pool en el almacén de
/// credenciales, que olvida quien llama). Se conserva la cadena, que es la statusline del usuario, y
/// se borra el resto. `true` si había algo que migrar.
fn migrate_from_pool(pool: &Path, dir: &Path) -> bool {
    if !pool.exists() {
        return false;
    }
    let _ = std::fs::create_dir_all(dir);
    for name in [CHAIN_FILE, ORIGINAL_FILE] {
        let (from, to) = (pool.join(name), dir.join(name));
        if from.exists() && !to.exists() {
            let _ = std::fs::copy(&from, &to);
        }
    }
    if let Err(error) = std::fs::remove_dir_all(pool) {
        log::warn!("no se pudo borrar {}: {error}", pool.display());
    }
    true
}

fn prune_payloads(dir: &Path, keep: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > keep);
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Una ventana de cuota de Claude.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub used_percentage: u8,
    /// Segundos Unix en que se reinicia la ventana.
    pub resets_at: Option<i64>,
}

/// La cuota de la cuenta según el payload más reciente de cualquier conversación.
#[derive(Debug, Clone, PartialEq)]
pub struct Quota {
    pub five_hour: Option<Window>,
    pub seven_day: Option<Window>,
    /// Cuándo lo escribió Claude.
    pub updated: SystemTime,
}

/// El payload más reciente. `None` si aún no hay ninguno con `rate_limits`. Se llama al pintar el
/// panel Agentes, así que el disco se lee como mucho cada pocos segundos.
pub fn latest_quota() -> Option<Quota> {
    use std::sync::Mutex;
    use std::time::Instant;
    static CACHE: Mutex<Option<(Instant, Option<Quota>)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some((at, quota)) = cache.as_ref()
        && at.elapsed() < Duration::from_secs(5)
    {
        return quota.clone();
    }
    let quota = latest_quota_in(&dir().join("statusline"));
    *cache = Some((Instant::now(), quota.clone()));
    quota
}

fn latest_quota_in(payloads: &Path) -> Option<Quota> {
    let mut files: Vec<(SystemTime, PathBuf)> = std::fs::read_dir(payloads)
        .ok()?
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files.into_iter().find_map(|(updated, path)| {
        let value: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
        let limits = &value["rate_limits"];
        let quota = Quota {
            five_hour: window(&limits["five_hour"]),
            seven_day: window(&limits["seven_day"]),
            updated,
        };
        (quota.five_hour.is_some() || quota.seven_day.is_some()).then_some(quota)
    })
}

fn window(value: &Value) -> Option<Window> {
    let used = value["used_percentage"].as_f64()?;
    Some(Window {
        used_percentage: used.round().clamp(0.0, 100.0) as u8,
        resets_at: resets_at(&value["resets_at"]),
    })
}

/// Claude documenta `resets_at` como segundos Unix, pero hay informes de cadenas ISO.
fn resets_at(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64().or_else(|| number.as_f64().map(|f| f as i64)),
        Value::String(text) => text.trim().parse::<i64>().ok().or_else(|| {
            chrono::DateTime::parse_from_rfc3339(text.trim()).ok().map(|date| date.timestamp())
        }),
        _ => None,
    }
    .filter(|seconds| *seconds > 0)
}

/// Aplica `enable` sobre `settings` usando `dir` para guardar la cadena. `Ok(true)` si cambió el
/// archivo. `helper` es el comando del helper (solo hace falta al activar).
pub fn apply_at(
    settings: &Path,
    dir: &Path,
    enable: bool,
    english: bool,
    helper: Option<&str>,
) -> Result<bool, String> {
    let Ok(Some(_lock)) = crate::atomic_file::try_lock(settings) else {
        return Err("settings.json está en uso; se reintentará".into());
    };
    let mut root: Value = match std::fs::read_to_string(settings) {
        Ok(raw) => serde_json::from_str(&raw).map_err(|error| {
            format!("{} no es JSON válido ({error}); no se toca", settings.display())
        })?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && enable => json!({}),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("no se puede leer {}: {error}", settings.display())),
    };

    let changed = if enable {
        let helper = helper.ok_or("no se encuentra poxiterminal-hook junto a la app")?;
        let outcome = enable_into(&mut root, &our_command(helper, dir, english))
            .ok_or("settings.json tiene un formato inesperado; no se toca")?;
        if let Some(previous) = &outcome.displaced {
            save_displaced(dir, previous)?;
        }
        outcome.changed
    } else {
        let original = std::fs::read_to_string(dir.join(ORIGINAL_FILE))
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok());
        let changed = disable_from(&mut root, original);
        if changed {
            let _ = std::fs::remove_file(dir.join(CHAIN_FILE));
            let _ = std::fs::remove_file(dir.join(ORIGINAL_FILE));
        }
        changed
    };

    if changed {
        backup_once(settings)?;
        let raw = serde_json::to_string_pretty(&root).map_err(|error| error.to_string())?;
        crate::atomic_file::write(settings, raw.as_bytes())
            .map_err(|error| format!("no se pudo escribir {}: {error}", settings.display()))?;
    }
    Ok(changed)
}

fn save_displaced(dir: &Path, previous: &Value) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let raw = serde_json::to_string_pretty(previous).map_err(|error| error.to_string())?;
    std::fs::write(dir.join(ORIGINAL_FILE), raw).map_err(|error| error.to_string())?;
    match previous["command"].as_str().filter(|command| !is_ours(command)) {
        Some(command) => std::fs::write(dir.join(CHAIN_FILE), command),
        None => match std::fs::remove_file(dir.join(CHAIN_FILE)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        },
    }
    .map_err(|error| error.to_string())
}

/// Copia intacta de `settings.json` antes del primer cambio de PoxiTerminal (la 0.4.x la llamaba
/// `.pool-bak`; si existe, ya cumple su papel).
fn backup_once(settings: &Path) -> Result<(), String> {
    let backup = settings.with_extension("json.poxiterminal-bak");
    if settings.with_extension("json.pool-bak").exists() {
        return Ok(());
    }
    if settings.exists() && !backup.exists() {
        std::fs::copy(settings, &backup)
            .map_err(|error| format!("no se pudo crear la copia de seguridad: {error}"))?;
    }
    Ok(())
}

/// ¿Está nuestra statusline instalada ahora mismo?
#[cfg(test)]
pub fn is_installed(settings: &Path) -> bool {
    std::fs::read_to_string(settings)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|root| root["statusLine"]["command"].as_str().map(is_ours))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELPER: &str =
        "C:/Users/Alexis/AppData/Local/Programs/PoxiTerminal/runtime/poxiterminal-hook.exe";
    const ORCA: &str = r#"if [ -z "${HOME-}" ]; then echo "x"; fi"#;

    fn ours() -> String {
        our_command(
            HELPER,
            Path::new(r"C:\Users\Alexis\AppData\Roaming\PoxiTerminal\claude-statusline"),
            false,
        )
    }

    #[test]
    fn command_uses_forward_slashes_and_quotes_only_when_needed() {
        assert_eq!(
            ours(),
            format!(
                "{HELPER} claude-statusline --dir C:/Users/Alexis/AppData/Roaming/PoxiTerminal/claude-statusline"
            )
        );
        let spaced = our_command(
            "C:/Program Files/P/poxiterminal-hook.exe",
            Path::new("D:/mis datos/sl"),
            true,
        );
        assert_eq!(
            spaced,
            "\"C:/Program Files/P/poxiterminal-hook.exe\" claude-statusline --dir \"D:/mis datos/sl\" --lang en"
        );
        assert!(is_ours(&ours()) && is_ours(&spaced) && !is_ours(ORCA));
    }

    #[test]
    fn the_04_pool_command_is_recognized_and_rewritten_in_place() {
        let old = format!("{HELPER} claude-statusline --dir C:/Users/Alexis/AppData/Roaming/PoxiTerminal/pool");
        let mut root = json!({"statusLine":{"type":"command","command":old}});
        let outcome = enable_into(&mut root, &ours()).unwrap();
        assert_eq!(outcome, Outcome { changed: true, displaced: None });
        assert_eq!(root["statusLine"]["command"], ours());
    }

    #[test]
    fn pool_migration_keeps_the_chain_and_deletes_the_rest() {
        let (_, base) = scratch("migrate");
        let pool = base.join("pool");
        let dir = base.join("claude-statusline");
        std::fs::create_dir_all(pool.join("statusline")).unwrap();
        std::fs::write(pool.join(CHAIN_FILE), ORCA).unwrap();
        std::fs::write(pool.join(ORIGINAL_FILE), "{}").unwrap();
        std::fs::write(pool.join("offsets.json"), "{}").unwrap();
        assert!(migrate_from_pool(&pool, &dir));
        assert!(!pool.exists());
        assert!(!migrate_from_pool(&pool, &dir));
        assert_eq!(std::fs::read_to_string(dir.join(CHAIN_FILE)).unwrap(), ORCA);
        assert!(dir.join(ORIGINAL_FILE).exists());
    }

    #[test]
    fn latest_quota_takes_the_newest_payload_with_rate_limits() {
        let (_, base) = scratch("quota");
        let payloads = base.join("statusline");
        std::fs::create_dir_all(&payloads).unwrap();
        assert_eq!(latest_quota_in(&payloads), None);
        std::fs::write(
            payloads.join("a.json"),
            r#"{"rate_limits":{"five_hour":{"used_percentage":21.6,"resets_at":1792012200},"seven_day":{"used_percentage":18}}}"#,
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(payloads.join("b.json"), r#"{"session_id":"sin cuota"}"#).unwrap();
        let quota = latest_quota_in(&payloads).unwrap();
        assert_eq!(
            quota.five_hour,
            Some(Window { used_percentage: 22, resets_at: Some(1_792_012_200) })
        );
        assert_eq!(quota.seven_day, Some(Window { used_percentage: 18, resets_at: None }));
    }

    #[test]
    fn enabling_without_a_previous_statusline_just_adds_it_and_keeps_everything_else() {
        let mut root = json!({"model":"opus","hooks":{"Stop":[]},"env":{"A":"1"}});
        let outcome = enable_into(&mut root, &ours()).unwrap();
        assert_eq!(outcome, Outcome { changed: true, displaced: None });
        assert_eq!(root["statusLine"]["type"], "command");
        assert_eq!(root["model"], "opus");
        assert_eq!(root["hooks"], json!({"Stop":[]}));
        // idempotente
        assert!(!enable_into(&mut root, &ours()).unwrap().changed);
    }

    #[test]
    fn an_existing_statusline_is_displaced_with_its_padding_kept() {
        let previous = json!({"type":"command","command":ORCA,"padding":2});
        let mut root = json!({"statusLine": previous.clone(), "z": 1});
        let outcome = enable_into(&mut root, &ours()).unwrap();
        assert_eq!(outcome.displaced, Some(previous));
        assert_eq!(root["statusLine"]["padding"], 2);
        assert!(is_ours(root["statusLine"]["command"].as_str().unwrap()));
        assert_eq!(root["z"], 1);
    }

    #[test]
    fn a_stale_path_of_ours_is_updated_in_place_without_displacing_anything() {
        let mut root = json!({"statusLine":{"type":"command","command":"D:/viejo/poxiterminal-hook.exe claude-statusline --dir D:/viejo"}});
        let outcome = enable_into(&mut root, &ours()).unwrap();
        assert_eq!(outcome, Outcome { changed: true, displaced: None });
        assert_eq!(root["statusLine"]["command"], ours());
    }

    #[test]
    fn disabling_restores_the_original_or_removes_the_key_and_never_touches_foreign_ones() {
        let original = json!({"type":"command","command":ORCA});
        let mut root = json!({"a":1,"statusLine":{"type":"command","command":ours()},"b":2});
        assert!(disable_from(&mut root, Some(original.clone())));
        assert_eq!(root["statusLine"], original);

        let mut none = json!({"a":1,"statusLine":{"type":"command","command":ours()},"b":2});
        assert!(disable_from(&mut none, None));
        assert_eq!(none, json!({"a":1,"b":2}));

        let mut foreign = json!({"statusLine":{"type":"command","command":ORCA}});
        assert!(!disable_from(&mut foreign, None));
        assert_eq!(foreign["statusLine"]["command"], ORCA);
        assert!(enable_into(&mut json!([]), &ours()).is_none());
    }

    fn scratch(name: &str) -> (PathBuf, PathBuf) {
        let base =
            std::env::temp_dir().join(format!("claude-statusline-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        (base.join("settings.json"), base)
    }

    #[test]
    fn full_cycle_on_disk_chains_orca_and_restores_it_byte_for_byte_in_meaning() {
        let (settings, base) = scratch("cycle");
        let pool = base.join("sl");
        let original = json!({"model":"opus","statusLine":{"type":"command","command":ORCA}});
        std::fs::write(&settings, serde_json::to_string_pretty(&original).unwrap()).unwrap();

        assert!(apply_at(&settings, &pool, true, false, Some(HELPER)).unwrap());
        assert_eq!(std::fs::read_to_string(pool.join("chain.txt")).unwrap(), ORCA);
        assert!(is_installed(&settings));
        assert!(settings.with_extension("json.poxiterminal-bak").exists());
        assert!(
            !apply_at(&settings, &pool, true, false, Some(HELPER)).unwrap(),
            "segunda vez: sin cambios"
        );

        assert!(apply_at(&settings, &pool, false, false, None).unwrap());
        let restored: Value =
            serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored, original);
        assert!(
            !pool.join("chain.txt").exists() && !pool.join("statusline-original.json").exists()
        );
        assert!(!is_installed(&settings));
    }

    #[test]
    fn broken_json_is_left_alone_and_a_missing_file_is_created_only_when_enabling() {
        let (settings, base) = scratch("broken");
        let pool = base.join("sl");
        std::fs::write(&settings, "{ roto").unwrap();
        assert!(apply_at(&settings, &pool, true, false, Some(HELPER)).is_err());
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), "{ roto");

        let (missing, base) = scratch("missing");
        let pool = base.join("sl");
        assert_eq!(apply_at(&missing, &pool, false, false, None), Ok(false));
        assert!(!missing.exists());
        assert!(apply_at(&missing, &pool, true, false, Some(HELPER)).unwrap());
        assert!(is_installed(&missing));
    }
}
