//! Tarjeta «Cuota de Claude» del panel Agentes: el % gastado de la ventana de 5 h y de la semanal,
//! con cuándo se reinicia cada una. Sale del último payload de la statusline de Claude
//! ([`crate::claude_statusline`]); si aún no hay ninguno, la tarjeta no aparece.

use super::*;
use crate::claude_statusline::{self, Window};
use crate::i18n::UiLanguage;

fn level_color(theme: &gpui_component::Theme, used: u8) -> gpui::Hsla {
    match used {
        0..50 => theme.success,
        50..80 => theme.warning,
        _ => theme.danger,
    }
}

fn countdown(language: UiLanguage, seconds: i64) -> String {
    let seconds = seconds.max(60);
    let (d, h, m) = (seconds / 86_400, seconds % 86_400 / 3600, seconds % 3600 / 60);
    if d > 0 {
        language
            .pick("{d} 天 {h} 小时", "{d} d {h} h")
            .replace("{d}", &d.to_string())
            .replace("{h}", &h.to_string())
    } else if h > 0 {
        language
            .pick("{h} 小时 {m} 分钟", "{h} h {m} min")
            .replace("{h}", &h.to_string())
            .replace("{m}", &m.to_string())
    } else {
        language.pick("{n} 分钟", "{n} min").replace("{n}", &m.max(1).to_string())
    }
}

fn muted(theme: &gpui_component::Theme, text: String) -> gpui::AnyElement {
    div().text_xs().text_color(theme.muted_foreground).child(text).into_any_element()
}

pub(super) fn render_quota_card(
    language: UiLanguage,
    theme: &gpui_component::Theme,
) -> Option<gpui::AnyElement> {
    let quota = claude_statusline::latest_quota()?;
    let now_s = chrono::Utc::now().timestamp();
    let ago = quota.updated.elapsed().map_or(0, |elapsed| elapsed.as_secs() as i64);
    let updated = if ago < 45 {
        language.pick("刚刚", "just now").to_owned()
    } else {
        language.pick("{t} 前更新", "updated {t} ago").replace("{t}", &countdown(language, ago))
    };
    let header = h_flex()
        .gap_2()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(language.pick("Claude 额度", "Claude quota")),
        )
        .child(muted(theme, updated));
    let section = |window: Option<&Window>, title: &str| {
        let head = h_flex().items_center().justify_between().child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .child(title.to_uppercase()),
        );
        let Some(window) = window else {
            return v_flex()
                .gap_1()
                .child(head)
                .child(muted(theme, language.pick("无数据", "No data").to_owned()))
                .into_any_element();
        };
        let head = head.children(window.resets_at.filter(|at| *at > now_s).map(|at| {
            muted(
                theme,
                language
                    .pick("{t} 后重置", "resets in {t}")
                    .replace("{t}", &countdown(language, at - now_s)),
            )
        }));
        let color = level_color(theme, window.used_percentage);
        let fill = f32::from(window.used_percentage) / 100.0;
        v_flex()
            .gap_2()
            .child(head)
            .child(
                h_flex()
                    .gap_2()
                    .items_end()
                    .child(
                        div()
                            .text_3xl()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(color)
                            .line_height(px(32.0))
                            .child(format!("{}%", window.used_percentage)),
                    )
                    .child(muted(theme, language.pick("已用", "used").to_owned())),
            )
            .child(
                div()
                    .w_full()
                    .h(px(8.0))
                    .rounded_full()
                    .bg(theme.muted)
                    .overflow_hidden()
                    .child(div().h_full().w(gpui::relative(fill)).rounded_full().bg(color)),
            )
            .into_any_element()
    };
    let body = v_flex()
        .gap_3()
        .child(header)
        .child(section(quota.five_hour.as_ref(), language.pick("5 小时", "5 hours")))
        .child(div().h(px(1.0)).w_full().bg(theme.border))
        .child(section(quota.seven_day.as_ref(), language.pick("本周", "Week")));
    Some(
        div()
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary.opacity(0.5))
            .child(body)
            .into_any_element(),
    )
}
