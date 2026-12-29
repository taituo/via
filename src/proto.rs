//! Wire format between the `via` command and the daemon: one JSON object per line.
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Request {
    /// Run one command for an agent and answer with one [`Response`].
    Run {
        agent: String,
        target: String,
        args: Vec<String>,
        #[serde(default)]
        session: Option<String>,
        /// The run that this command is a step of.
        #[serde(default)]
        run: Option<u64>,
    },
    /// Sent on a watch connection: a person does something on an agent's page.
    Hand { on: (String, String), hand: Hand },
    /// Starts a run, whose steps belong together. The answer is its ID, and later a line if someone
    /// stops it. The connection stays open until the run ends.
    Begin { agent: String, name: String, args: usize },
    /// Sent on a run's connection when its script has ended.
    End { code: i32 },
    /// Stops the run with this ID.
    Halt { run: u64 },
    /// Stream [`Event`]s until the connection closes.
    Watch,
    /// Sent on a watch connection: whose page to show. `None` follows the latest activity.
    /// With `light`, frames hold the page's outline instead of a picture.
    /// A `smooth` watcher takes every picture the browser can give; others get a few in a second.
    Focus {
        on: Option<(String, String)>,
        light: bool,
        #[serde(default)]
        smooth: bool,
    },
    Stop,
}

/// What a person does by hand. Places are fractions of the picture's width and height.
#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "do", rename_all = "lowercase")]
pub enum Hand {
    Click { x: f64, y: f64 },
    Scroll { x: f64, y: f64, by: f64 },
    Text { text: String },
    Key { key: String },
}

#[derive(Serialize, Deserialize, Debug, Default)]
pub struct Response {
    pub code: i32,
    pub out: String,
    /// A file for the caller to save, as base64. The daemon may run on another machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<FileOut>,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct FileOut {
    pub path: String,
    pub data: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Run,
    Ok,
    Err,
}

/// One command in the activity log. Typed text never appears in it.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Entry {
    pub id: u64,
    /// Milliseconds since the Unix epoch.
    pub at: i64,
    pub agent: String,
    pub target: String,
    pub cmd: String,
    pub status: Status,
    pub result: String,
    pub ms: u64,
    /// The agent's own session as `harness:id`, which leads to its transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// For a step, the entry of the run it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<u64>,
}

/// The target name in a run's own entry. No real target can have it.
pub const RUN: &str = "run";

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Frame {
    pub target: String,
    pub agent: String,
    pub tab: String,
    pub url: String,
    pub title: String,
    /// A base64 JPEG, or empty when `outline` is set.
    pub jpeg: String,
    #[serde(default)]
    pub outline: String,
    /// The agent's latest click or field: a number that grows, and fractions of the width and height.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub point: Option<(u64, f64, f64)>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct TargetInfo {
    pub name: String,
    /// `local` or the Rex host the browser runs on.
    pub place: String,
    /// `off`, `starting`, `up`, or `lost`.
    pub state: String,
    pub browser: String,
    pub agents: Vec<AgentInfo>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct AgentInfo {
    pub name: String,
    pub tab: String,
    pub tabs: usize,
    pub url: String,
    pub title: String,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "ev", rename_all = "lowercase")]
pub enum Event {
    Entry(Entry),
    Frame(Frame),
    Targets { list: Vec<TargetInfo> },
}
