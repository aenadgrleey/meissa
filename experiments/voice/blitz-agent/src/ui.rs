use crate::state::UiState;
use dioxus::prelude::*;

pub fn app() -> Element {
    let mut signal = use_context::<Signal<UiState>>();
    let s = signal();
    let status = match (s.auto, s.temperature_c == s.target_c) {
        (true, true) => "Цель достигнута",
        (true, false) => "Агент работает",
        _ => "Ручное управление",
    };
    let label = if s.auto {
        "Выключить агента".to_owned()
    } else {
        format!("Довести до {} °C", s.target_c)
    };
    let fill = (s.temperature_c - s.min_c) * 480 / (s.max_c - s.min_c);
    rsx! {
        div { class: "panel",
            div { id:"climate.title",class: "caption", "BLITZ    /    КЛИМАТ" }
            div { id:"living.room",class: "room", "{s.room}" }
            div { class:"row",
                div { id:"living.temperature",class: "value", "{s.temperature_c} °C" }
                div { class:"goal",
                    div { id:"living.goal_label",class:"caption","ЦЕЛЬ" }
                    div { id:"living.target",class:"target", "{s.target_c} °C" }
                }
            }
            div { class: "track", div { style: "height: 6px; width: {fill}px; background-color: #f4b075;" } }
            div { class: "row",
                button { id:"living.cool", disabled: (!s.can_step(-1)).then_some(true), onclick:move |_| signal.write().step(-1), "Холоднее" }
                button { id:"living.warm", disabled: (!s.can_step(1)).then_some(true), onclick:move |_| signal.write().step(1), "Теплее" }
            }
            div { id:"living.status",class: "mode", "{status}" }
            button { id:"living.auto", onclick:move |_| signal.write().set_auto(!s.auto), "{label}" }
        }
    }
}
