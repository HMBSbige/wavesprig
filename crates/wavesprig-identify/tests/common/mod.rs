#![allow(dead_code, reason = "各测试文件只用到其中一部分")]

use wavesprig_core::{App, AppName, Qpc, QpcFrequency};
use wavesprig_identify::{Session, SessionId, SessionState, Snapshot};

pub const FREQUENCY: QpcFrequency = QpcFrequency::new(10_000_000).unwrap();

pub fn ms(t: u64) -> Qpc {
    Qpc::from_ticks(t * 10_000)
}

pub fn app(name: &str) -> App {
    App::Process(AppName::new(name).unwrap())
}

pub fn label_app(label: u8) -> Option<App> {
    match label {
        0 => None,
        1 => Some(App::SystemSounds),
        n => Some(app(&format!("app{n}.exe"))),
    }
}

pub fn session(id: u64, app: Option<App>, state: SessionState) -> Session {
    Session {
        id: SessionId::new(id),
        app,
        state,
    }
}

pub fn snapshot(started_ms: u64, finished_ms: u64, sessions: Vec<Session>) -> Snapshot {
    Snapshot {
        started: ms(started_ms),
        finished: ms(finished_ms),
        sessions,
    }
}

pub struct Prng(u64);

impl Prng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    pub fn range(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.unit()
    }

    pub fn below(&mut self, low: u64, high: u64) -> u64 {
        low + self.next_u64() % (high - low).max(1)
    }

    pub fn chance(&mut self, p: f64) -> bool {
        self.unit() < p
    }

    /// 标准正态（Box–Muller）。
    pub fn normal(&mut self) -> f64 {
        let u = self.unit().max(1e-12);
        (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * self.unit()).cos()
    }
}
