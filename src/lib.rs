use serde::{Deserialize, Serialize};

pub mod coverage;
pub mod mutate;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Test {
    pub id: String,
    pub name: String,
    pub file: String,
    pub line: usize,
    pub status: String,
    #[serde(default)]
    pub duration_ms: u64,
    pub message: Option<String>,
}
