//! Posición y tamaño de la ventana principal entre sesiones (`window_geometry` en los ajustes:
//! `x,y,ancho,alto,maximizada`, en píxeles lógicos).
//!
//! Se recuerda la ventana normal usada más recientemente. Al abrir, solo la primera ventana la
//! reutiliza (las siguientes se abrirían exactamente encima) y solo si sigue cabiendo en alguna
//! pantalla conectada: si se desconectó el monitor, vuelve al centrado de siempre.

use std::sync::Mutex;

use gpui::{App, Bounds, Pixels, WindowBounds, point, px, size};

const KEY: &str = "window_geometry";

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Geometry {
    pub bounds: Bounds<Pixels>,
    pub maximized: bool,
}

fn parse(text: &str) -> Option<Geometry> {
    let parts: Vec<f32> = text.split(',').map(|part| part.trim().parse().ok()).collect::<Option<_>>()?;
    let [x, y, width, height, maximized] = parts[..] else { return None };
    (width >= 200.0 && height >= 150.0 && [x, y, width, height].iter().all(|v| v.is_finite())).then(
        || Geometry {
            bounds: Bounds::new(point(px(x), px(y)), size(px(width), px(height))),
            maximized: maximized != 0.0,
        },
    )
}

fn format(geometry: Geometry) -> String {
    let Bounds { origin, size } = geometry.bounds;
    format!(
        "{:.0},{:.0},{:.0},{:.0},{}",
        f32::from(origin.x),
        f32::from(origin.y),
        f32::from(size.width),
        f32::from(size.height),
        u8::from(geometry.maximized)
    )
}

/// La geometría guardada, si al menos la barra de título queda dentro de una pantalla.
pub(super) fn load(cx: &App) -> Option<Geometry> {
    let raw = nebula_settings::RawSettings::load();
    let geometry = parse(raw.value(KEY)?)?;
    let title = Bounds::new(geometry.bounds.origin, size(geometry.bounds.size.width, px(40.0)));
    cx.displays()
        .iter()
        .any(|display| display.visible_bounds().intersects(&title))
        .then_some(geometry)
}

/// Guarda la geometría de la ventana normal más reciente si ha cambiado. Va en el autoguardado
/// de 1 Hz, así que no escribe nada mientras no se mueva la ventana.
pub(super) fn remember(cx: &mut App) {
    static LAST: Mutex<Option<String>> = Mutex::new(None);
    let Some(entry) = super::entries_by_mru(cx).into_iter().last() else { return };
    let Ok(bounds) = entry.handle.update(cx, |_, window, _| window.window_bounds()) else {
        return;
    };
    let geometry = match bounds {
        WindowBounds::Windowed(bounds) => Geometry { bounds, maximized: false },
        WindowBounds::Maximized(bounds) | WindowBounds::Fullscreen(bounds) => {
            Geometry { bounds, maximized: true }
        },
    };
    let text = format(geometry);
    let mut last = LAST.lock().unwrap_or_else(|poison| poison.into_inner());
    if last.as_deref() == Some(text.as_str()) {
        return;
    }
    match nebula_settings::persist_keys(&[(KEY, text.clone())]) {
        Ok(()) => *last = Some(text),
        Err(error) => log::warn!("no se pudo guardar la posición de la ventana: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_round_trips_and_rejects_garbage() {
        let geometry = Geometry {
            bounds: Bounds::new(point(px(-1200.0), px(80.0)), size(px(1300.0), px(800.0))),
            maximized: true,
        };
        assert_eq!(format(geometry), "-1200,80,1300,800,1");
        assert_eq!(parse(&format(geometry)), Some(geometry));
        for bad in ["", "1,2,3", "0,0,10,10,0", "a,b,c,d,e", "0,0,800,600,0,9", "0,0,inf,600,0"] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
    }
}
