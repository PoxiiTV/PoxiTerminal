//! Congelar y despertar procesos (sesiones de IA dormidas).
//!
//! * Windows: `NtSuspendProcess`/`NtResumeProcess` (todos los hilos de una vez) y, al congelar, se
//!   vacía el conjunto de trabajo para que la memoria física quede libre (pasa al archivo de
//!   paginación y vuelve sola al despertar).
//! * macOS/Linux: `SIGSTOP`/`SIGCONT`; el sistema ya comprime o pagina la memoria de un proceso
//!   parado.
//!
//! Errores silenciosos a propósito: si un proceso ya no existe no hay nada que congelar.

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
        PROCESS_SUSPEND_RESUME, PROCESS_TERMINATE, SetProcessWorkingSetSize, TerminateProcess,
    };

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtSuspendProcess(process: HANDLE) -> i32;
        fn NtResumeProcess(process: HANDLE) -> i32;
    }

    fn with_process(pid: u32, access: u32, action: impl FnOnce(HANDLE) -> bool) -> bool {
        // SAFETY: OpenProcess devuelve null si falla; el handle se cierra siempre.
        unsafe {
            let handle = OpenProcess(access, 0, pid);
            if handle.is_null() {
                return false;
            }
            let done = action(handle);
            CloseHandle(handle);
            done
        }
    }

    pub fn freeze(pid: u32) -> bool {
        let access = PROCESS_SUSPEND_RESUME | PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION;
        with_process(pid, access, |handle| {
            // SAFETY: handle válido con los permisos pedidos.
            let suspended = unsafe { NtSuspendProcess(handle) } >= 0;
            if suspended {
                // (-1, -1) = vaciar el conjunto de trabajo.
                unsafe { SetProcessWorkingSetSize(handle, usize::MAX, usize::MAX) };
            }
            suspended
        })
    }

    pub fn thaw(pid: u32) -> bool {
        with_process(pid, PROCESS_SUSPEND_RESUME, |handle| {
            // SAFETY: handle válido con PROCESS_SUSPEND_RESUME.
            unsafe { NtResumeProcess(handle) >= 0 }
        })
    }

    pub fn kill(pid: u32) -> bool {
        with_process(pid, PROCESS_TERMINATE, |handle| {
            // SAFETY: handle válido con PROCESS_TERMINATE.
            unsafe { TerminateProcess(handle, 1) != 0 }
        })
    }
}

#[cfg(unix)]
mod imp {
    fn signal(pid: u32, signal: libc::c_int) -> bool {
        let Ok(pid) = libc::pid_t::try_from(pid) else { return false };
        // SAFETY: kill() solo envía una señal; un pid inexistente devuelve error.
        pid > 0 && unsafe { libc::kill(pid, signal) } == 0
    }

    pub fn freeze(pid: u32) -> bool {
        signal(pid, libc::SIGSTOP)
    }

    pub fn thaw(pid: u32) -> bool {
        signal(pid, libc::SIGCONT)
    }

    pub fn kill(pid: u32) -> bool {
        // Un proceso parado no atiende SIGTERM hasta que sigue: se despierta antes.
        signal(pid, libc::SIGCONT);
        signal(pid, libc::SIGKILL)
    }
}

/// Congela `pid` y libera su memoria física. `false` si no se pudo (ya no existe, sin permiso).
pub(crate) fn freeze(pid: u32) -> bool {
    imp::freeze(pid)
}

/// Despierta un proceso congelado con [`freeze`].
pub(crate) fn thaw(pid: u32) -> bool {
    imp::thaw(pid)
}

/// Termina `pid` (aunque esté congelado).
pub(crate) fn kill(pid: u32) -> bool {
    imp::kill(pid)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    #[test]
    fn a_frozen_child_can_be_thawed_and_killed() {
        #[cfg(windows)]
        let mut child = {
            let mut command = std::process::Command::new("cmd");
            command.args(["/c", "ping -n 30 127.0.0.1 >nul"]);
            crate::platform::process::hidden_command(&mut command).spawn().unwrap()
        };
        #[cfg(unix)]
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let pid = child.id();
        assert!(super::freeze(pid));
        assert!(super::thaw(pid));
        assert!(super::freeze(pid));
        assert!(super::kill(pid));
        let started = std::time::Instant::now();
        while child.try_wait().unwrap().is_none() {
            assert!(started.elapsed() < Duration::from_secs(5), "el proceso no terminó");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
