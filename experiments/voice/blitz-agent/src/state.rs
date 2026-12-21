use serde::Serialize;

// This is the actual Dioxus signal payload. Expose only UI data intended for the agent.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct UiState {
    pub room: &'static str,
    pub temperature_c: i32,
    pub target_c: i32,
    pub min_c: i32,
    pub max_c: i32,
    pub auto: bool,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            room: "Гостиная",
            temperature_c: 18,
            target_c: 22,
            min_c: 14,
            max_c: 30,
            auto: false,
        }
    }
}

impl UiState {
    pub fn can_step(self, delta: i32) -> bool {
        (self.min_c..=self.max_c).contains(&(self.temperature_c + delta))
    }
    pub fn step(&mut self, delta: i32) {
        if self.can_step(delta) {
            self.temperature_c += delta;
        }
    }
    pub fn set_auto(&mut self, enabled: bool) {
        self.auto = enabled;
    }
    pub fn set_target(&mut self, celsius: i32) -> bool {
        if !(self.min_c..=self.max_c).contains(&celsius) {
            return false;
        }
        self.target_c = celsius;
        true
    }
}
