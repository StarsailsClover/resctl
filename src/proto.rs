// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 StarsailsClover
//! Wire protocol: one JSON line per request, one per response.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Req {
    Ping,
    Declare {
        name: String,
        ram_mb: u64,
        disk_mb: u64,
        eta_secs: u64,
        purpose: String,
        pid: Option<u32>,
        persistent: bool,
        workdir: String,
        session: String,
        caller_pid: u32,
    },
    Claim {
        ticket: String,
    },
    Bind {
        ticket: String,
        pid: u32,
    },
    Report {
        ticket: String,
        ram_mb: u64,
    },
    Release {
        ticket: String,
        note: Option<String>,
        checkpoint: Option<String>,
        kill: bool,
        exit_code: Option<i32>,
    },
    Status,
    Ticket {
        ticket: String,
    },
    Explain {
        ticket: String,
    },
    Confirm {
        code: String,
        caller_pid: u32,
    },
    Deny {
        code: String,
        caller_pid: u32,
    },
    CheckpointList,
    CheckpointShow {
        ticket: String,
    },
    ConfigGet {
        key: Option<String>,
    },
    ConfigSet {
        key: String,
        value: String,
    },
    Stop,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope {
    pub token: String,
    pub req: Req,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Resp {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Resp {
    pub fn ok(data: serde_json::Value) -> Resp {
        Resp {
            ok: true,
            data: Some(data),
            error: None,
        }
    }
    pub fn err(msg: impl Into<String>) -> Resp {
        Resp {
            ok: false,
            data: None,
            error: Some(msg.into()),
        }
    }
}
