//! Sesiones de Claude dormidas: una pestaña con Claude parado no debería gastar RAM.
//!
//! Solo se duermen las pestañas que no estás viendo; al entrar en una dormida se despierta sola
//! (también con cualquier tecla).
//!
//! * **Congelada** tras [`FREEZE_AFTER`] sin teclear ni recibir salida, si Claude no está
//!   trabajando ni tiene comandos en segundo plano: el proceso (y sus servidores MCP) se pausa y su
//!   memoria física se libera. La primera tecla lo despierta al instante, tal cual estaba.
//! * **Cerrada** tras [`CLOSE_AFTER`]: se termina el proceso (0 MB) y se recuerda la conversación;
//!   la primera tecla la reanuda con `claude --resume <id>` (esa tecla no se envía).
//!
//! Solo para Claude en local: en SSH o WSL el proceso no es de este sistema.

use std::time::{Duration, Instant};

use gpui::Context;

use super::TerminalView;
use crate::ai_agents::AgentKind;
use crate::runtime_api::RuntimeTaskState;
use crate::session::AgentSession;

const FREEZE_AFTER: Duration = Duration::from_secs(5 * 60);
const CLOSE_AFTER: Duration = Duration::from_secs(60 * 60);

/// Solo en desarrollo: `POXITERMINAL_DEBUG_SLEEP_SECS=N` congela a los N s y cierra a los 3N s.
fn thresholds() -> (Duration, Duration) {
    #[cfg(debug_assertions)]
    if let Some(secs) =
        std::env::var("POXITERMINAL_DEBUG_SLEEP_SECS").ok().and_then(|v| v.parse::<u64>().ok())
    {
        return (Duration::from_secs(secs), Duration::from_secs(secs * 3));
    }
    (FREEZE_AFTER, CLOSE_AFTER)
}
/// Tras un intento fallido (había trabajo en segundo plano) no se vuelve a mirar el árbol de
/// procesos hasta pasado este tiempo: enumerar todos los procesos no es gratis.
const RETRY_AFTER: Duration = Duration::from_secs(60);

#[derive(Default)]
enum Stage {
    #[default]
    Awake,
    Frozen { pids: Vec<u32> },
    Closed { agent: AgentSession },
}

pub(in crate::gpui_shell::terminal) struct SleepState {
    /// «No dormir esta pestaña» (menú contextual): se trata como si estuviera a la vista.
    keep_awake: bool,
    last_activity: Instant,
    next_check: Option<Instant>,
    stage: Stage,
}

impl Default for SleepState {
    fn default() -> Self {
        Self {
            keep_awake: false,
            last_activity: Instant::now(),
            next_check: None,
            stage: Stage::Awake,
        }
    }
}

impl SleepState {
    /// Hubo salida o entrada: el reloj de inactividad vuelve a cero.
    pub(super) fn note_activity(&mut self) {
        self.last_activity = Instant::now();
    }

    pub(super) fn is_asleep(&self) -> bool {
        !matches!(self.stage, Stage::Awake)
    }

    /// La conversación de una sesión cerrada, para guardarla en la sesión del espacio de trabajo y
    /// reanudarla al volver a abrir PoxiTerminal.
    pub(super) fn closed_agent(&self) -> Option<&AgentSession> {
        match &self.stage {
            Stage::Closed { agent } => Some(agent),
            _ => None,
        }
    }
}

/// ¿Guardó Claude la conversación `id`? (`~/.claude/projects/<proyecto>/<id>.jsonl`)
fn transcript_exists(id: &str) -> bool {
    let Some(projects) = crate::ai_hook::claude_config_dir().map(|dir| dir.join("projects")) else {
        return false;
    };
    let file = format!("{id}.jsonl");
    std::fs::read_dir(projects)
        .into_iter()
        .flatten()
        .flatten()
        .any(|project| project.path().join(&file).is_file())
}

/// Estados de Claude en los que se puede dormir: esperando al usuario, sin nada pendiente.
fn resting(state: RuntimeTaskState) -> bool {
    matches!(state, RuntimeTaskState::Idle | RuntimeTaskState::Finished)
}

impl TerminalView {
    pub(crate) fn is_asleep(&self) -> bool {
        self.sleep.is_asleep()
    }

    pub(crate) fn keep_awake(&self) -> bool {
        self.sleep.keep_awake
    }

    /// «No dormir esta pestaña». Si ya dormía, despierta en el siguiente tic del vigilante.
    pub(crate) fn set_keep_awake(&mut self, keep_awake: bool, cx: &mut Context<Self>) {
        self.sleep.keep_awake = keep_awake;
        cx.emit(super::TerminalViewEvent::TitleChanged);
        cx.notify();
    }

    /// Programa de la sesión cerrada por dormir («claude»), para que la pestaña conserve su
    /// icono aunque el proceso ya no exista.
    pub(crate) fn sleep_closed_agent_source(&self) -> Option<&str> {
        self.sleep.closed_agent().map(|agent| agent.source.as_str())
    }

    /// Lo llama el vigilante de 1 Hz del espacio de trabajo. `visible`: la pestaña de este panel
    /// es la que se está viendo.
    pub(crate) fn sleep_tick(&mut self, enabled: bool, visible: bool, cx: &mut Context<Self>) {
        if visible || self.sleep.keep_awake {
            // Mirarla (o tenerla marcada para no dormir) cuenta como usarla: nunca se duerme y,
            // si lo estaba, despierta.
            self.wake_any(cx);
            return;
        }
        let idle = self.sleep.last_activity.elapsed();
        let (freeze_after, close_after) = thresholds();
        match &self.sleep.stage {
            Stage::Awake => {
                if !enabled
                    || idle < freeze_after
                    || self.sleep.next_check.is_some_and(|at| Instant::now() < at)
                {
                    return;
                }
                self.sleep.next_check = Some(Instant::now() + RETRY_AFTER);
                self.try_freeze(cx);
            },
            Stage::Frozen { .. } if !enabled => self.wake(cx),
            Stage::Frozen { pids } if idle >= close_after => {
                let pids = pids.clone();
                self.close_frozen(pids, cx);
            },
            _ => {},
        }
    }

    fn try_freeze(&mut self, cx: &mut Context<Self>) {
        if self.ssh_destination.is_some() || self.exited.is_some() {
            return;
        }
        let is_claude = self
            .session_agent()
            .is_some_and(|agent| AgentKind::parse(&agent.source) == Some(AgentKind::Claude));
        if !is_claude || !resting(self.runtime_task_state()) {
            return;
        }
        let Some(shell_pid) = self.session.as_ref().map(|session| session.shell_pid) else {
            return;
        };
        let Some(pids) = crate::process_tree::idle_agent_tree(shell_pid, AgentKind::Claude) else {
            return;
        };
        let frozen: Vec<u32> =
            pids.into_iter().filter(|pid| crate::platform::process_freeze::freeze(*pid)).collect();
        if frozen.is_empty() {
            return;
        }
        log::info!("pane {}: Claude congelado ({} procesos)", self.pane_id, frozen.len());
        self.sleep.stage = Stage::Frozen { pids: frozen };
        cx.emit(super::TerminalViewEvent::TitleChanged);
        cx.notify();
    }

    fn close_frozen(&mut self, pids: Vec<u32>, cx: &mut Context<Self>) {
        // Sin id, o sin transcript en disco (Claude no guarda una conversación sin mensajes), no
        // se podría reanudar: se queda congelada.
        let Some(agent) = self
            .session_agent()
            .filter(|agent| agent.session_id.as_deref().is_some_and(transcript_exists))
        else {
            return;
        };
        for pid in &pids {
            crate::platform::process_freeze::kill(*pid);
        }
        self.reset_agent_modes();
        log::info!("pane {}: Claude cerrado por llevar mucho sin uso", self.pane_id);
        self.sleep.stage = Stage::Closed { agent };
        cx.emit(super::TerminalViewEvent::TitleChanged);
        cx.notify();
    }

    /// Claude deja activados modos del terminal (ratón, foco, pegado entre corchetes, teclado
    /// extendido) que nadie apaga si muere sin salir: cada movimiento del ratón acabaría escrito en
    /// el shell como `[<35;118;28M` y la línea sucia impediría reanudar. Se apagan aquí.
    ///
    /// La pantalla no se borra: ConPTY solo envía cambios y no volvería a pintar el prompt, con lo
    /// que nunca se vería «listo» para escribir `claude --resume`. La tarjeta de [`Stage::Closed`]
    /// ya tapa los restos.
    fn reset_agent_modes(&mut self) {
        const RESET: &[u8] = b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?1015l\
            \x1b[?1004l\x1b[?2004l\x1b[=0;1u\x1b[?25h";
        let Some(session) = &self.session else { return };
        let mut term = session.term.lock();
        let mut parser: nebula_terminal::vte::ansi::Processor =
            nebula_terminal::vte::ansi::Processor::new();
        parser.advance(&mut *term, RESET);
    }

    fn wake(&mut self, cx: &mut Context<Self>) {
        if let Stage::Frozen { pids } = std::mem::take(&mut self.sleep.stage) {
            for pid in pids.iter().rev() {
                crate::platform::process_freeze::thaw(*pid);
            }
            log::info!("pane {}: Claude despertado", self.pane_id);
        }
        self.sleep.note_activity();
        self.sleep.next_check = None;
        cx.emit(super::TerminalViewEvent::TitleChanged);
        cx.notify();
    }

    /// Antes de enviar lo que teclea el usuario. `true` si la tecla se ha usado para reanudar una
    /// sesión cerrada y no debe llegar al shell.
    pub(super) fn wake_for_input(&mut self, cx: &mut Context<Self>) -> bool {
        self.wake_any(cx)
    }

    /// Despierta lo que esté dormido. `true` si había que reanudar una sesión cerrada.
    fn wake_any(&mut self, cx: &mut Context<Self>) -> bool {
        self.sleep.note_activity();
        match std::mem::take(&mut self.sleep.stage) {
            Stage::Awake => false,
            frozen @ Stage::Frozen { .. } => {
                self.sleep.stage = frozen;
                self.wake(cx);
                false
            },
            Stage::Closed { agent } => {
                log::info!("pane {}: reanudando Claude", self.pane_id);
                self.restore_agent(agent, cx);
                // El shell está en su prompt (se cerró su programa), pero la línea conserva restos
                // de la caja de Claude a la derecha y la detección de «listo» nunca pasaría.
                self.flush_pending_shell_command_with(true, cx);
                cx.emit(super::TerminalViewEvent::TitleChanged);
                true
            },
        }
    }
}

impl TerminalView {
    /// Tarjeta sobre el panel mientras Claude duerme. Congelado, la pantalla sigue siendo válida y
    /// la tarjeta es pequeña; cerrado, lo que queda es el shell pintado encima de la interfaz de
    /// Claude, así que se tapa entero hasta que se reanude.
    pub(super) fn render_sleep_overlay(&self, cx: &gpui::App) -> Option<gpui::AnyElement> {
        use gpui::{IntoElement as _, ParentElement as _, Styled as _, div, px};
        use gpui_component::ActiveTheme as _;

        let closed = match &self.sleep.stage {
            Stage::Awake => return None,
            Stage::Frozen { .. } => false,
            Stage::Closed { .. } => true,
        };
        let language = super::ui_language();
        let theme = cx.theme();
        let title = language.pick("Claude 正在休眠", "Claude is asleep");
        let detail = if closed {
            language.pick(
                "已关闭以释放内存。按任意键继续这段对话。",
                "Closed to free memory. Press any key to resume the conversation.",
            )
        } else {
            language.pick(
                "已冻结，几乎不占内存。按任意键即可唤醒。",
                "Frozen, using almost no memory. Press any key to wake it up.",
            )
        };
        let card = div()
            .flex()
            .flex_col()
            .gap_1()
            .px_4()
            .py_3()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover.opacity(0.92))
            .shadow_lg()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(
                        div()
                            .font_family(crate::font_install::REQUIRED_FONT_FAMILY)
                            .text_color(theme.muted_foreground)
                            .child("\u{f04b2}"),
                    )
                    .child(title),
            )
            .child(div().text_xs().text_color(theme.muted_foreground).child(detail));
        let layer = div().absolute().top_0().left_0().size_full().flex();
        Some(if closed {
            layer.items_center().justify_center().bg(theme.background).child(card)
        } else {
            layer.items_start().justify_end().p(px(12.0)).child(card)
        }
        .into_any_element())
    }
}

impl Drop for SleepState {
    /// Un panel que se cierra con Claude congelado no puede dejar procesos parados huérfanos.
    fn drop(&mut self) {
        if let Stage::Frozen { pids } = &self.stage {
            for pid in pids {
                crate::platform::process_freeze::thaw(*pid);
            }
        }
    }
}
