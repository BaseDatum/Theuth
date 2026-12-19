//! Capability requirements for chat and new-chat surfaces.
//!
//! Direct port of `crates/desktop/ui/src/components/chat/requirements.ts`.

/// Field-level requirement on an OpenRPC method parameter or result schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldRequirement {
    pub method: &'static str,
    pub parameter: Option<&'static str>,
    pub path: &'static [&'static str],
    pub value: Option<&'static str>,
}

/// Panel-owned engine capability requirements (mirrors `Requirements` in `rpc/discovery.ts`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Requirements {
    pub methods: &'static [&'static str],
    pub topics: &'static [&'static str],
    pub fields: &'static [FieldRequirement],
}

pub const BROADCAST_REQUIREMENTS: Requirements = Requirements {
    methods: &["broadcast", "list_sessions"],
    topics: &[],
    fields: &[],
};

pub const SHARE_REQUIREMENTS: Requirements = Requirements {
    methods: &["a2a_exports", "a2a_export_put", "contact_list", "contact_update"],
    topics: &[],
    fields: &[],
};

pub const TERMINAL_REQUIREMENTS: Requirements = Requirements {
    methods: &[
        "cell_attach",
        "cell_detach",
        "cell_input",
        "list_terminals",
        "mesh_status",
        "pty_input",
        "pty_resize",
        "subscribe_pty",
        "unsubscribe_pty",
    ],
    topics: &[],
    fields: &[],
};

pub const PRIVATE_REQUIREMENTS: Requirements = Requirements {
    methods: &[],
    topics: &[],
    fields: &[
        FieldRequirement {
            method: "create_session",
            parameter: Some("options"),
            path: &["retention"],
            value: Some("private"),
        },
        FieldRequirement {
            method: "create_session",
            parameter: Some("options"),
            path: &["view"],
            value: None,
        },
    ],
};

pub const ENDLESS_REQUIREMENTS: Requirements = Requirements {
    methods: &["endless_settings_get", "session_memory"],
    topics: &["agent.endless-progress@1"],
    fields: &[FieldRequirement {
        method: "create_session",
        parameter: Some("options"),
        path: &["memory"],
        value: Some("endless"),
    }],
};

pub const LOG_REQUIREMENTS: Requirements = Requirements {
    methods: &[
        "log_index_status",
        "log_settings_get",
        "session_memory",
        "set_session_memory",
    ],
    topics: &[],
    fields: &[FieldRequirement {
        method: "create_session",
        parameter: Some("options"),
        path: &["memory"],
        value: Some("log"),
    }],
};

pub const MEMORY_REQUIREMENTS: Requirements = Requirements {
    methods: &[
        "endless_fold",
        "endless_pause",
        "endless_recall",
        "endless_retry",
        "endless_settings_get",
        "endless_zoom",
        "list_models",
        "session_memory",
        "set_model_favorite",
        "set_session_compactor_effort",
        "set_session_compactor_model",
        "set_session_memory",
        "set_session_view_bytes",
        "test_summary_call",
    ],
    topics: &["agent.endless-progress@1"],
    fields: &[],
};

pub const SESSION_COST_REQUIREMENTS: Requirements = Requirements {
    methods: &["session_cost"],
    topics: &[],
    fields: &[],
};

pub const MESSAGING_REQUIREMENTS: Requirements = Requirements {
    methods: &[
        "answer_peer_request",
        "get_communication",
        "list_peer_messages",
        "list_peers",
        "peer_message",
        "set_peer_scope",
    ],
    topics: &[
        "agent.communication@1",
        "agent.peer-message@1",
        "agent.peer-delivered@1",
    ],
    fields: &[],
};

pub const TOOLS_REQUIREMENTS: Requirements = Requirements {
    methods: &[
        "add_mcp_server",
        "list_mcp",
        "mcp_login",
        "mcp_logout",
        "mcp_status",
        "remove_mcp_server",
        "set_mcp_gate",
        "set_mcp_hidden",
        "set_mcp_home",
    ],
    topics: &["tools.mcp-progress@1"],
    fields: &[],
};

pub const MCP_POWER_REQUIREMENTS: Requirements = Requirements {
    methods: &["mcp_start", "set_mcp_gate"],
    topics: &[],
    fields: &[],
};

pub const CONTEXT_REQUIREMENTS: Requirements = Requirements {
    methods: &["list_models"],
    topics: &[],
    fields: &[],
};

pub const BROWSER_REQUIREMENTS: Requirements = Requirements {
    methods: &["browser_screenshot"],
    topics: &["browser.events@1"],
    fields: &[],
};

pub const APPROVALS_REQUIREMENTS: Requirements = Requirements {
    methods: &["list_sessions", "resolve_approval"],
    topics: &[],
    fields: &[],
};

pub const MODEL_REQUIREMENTS: Requirements = Requirements {
    methods: &[
        "advisor_status",
        "list_models",
        "list_sessions",
        "set_advisor",
        "set_effort",
        "set_model",
        "set_model_favorite",
    ],
    topics: &["agent.events@1"],
    fields: &[],
};

pub const SESSION_MENU_REQUIREMENTS: Requirements = Requirements {
    methods: &[
        "cancel_job",
        "get_approvals",
        "get_communication",
        "get_prompt",
        "list_jobs",
        "list_sessions",
        "load_session",
        "rename_session",
        "set_approvals",
        "set_communication",
    ],
    topics: &[],
    fields: &[],
};

pub const WINDOW_REQUIREMENTS: Requirements = Requirements {
    methods: &[
        "window_open",
        "window_input",
        "window_resize",
        "window_focus",
        "window_control_mode",
    ],
    topics: &[],
    fields: &[],
};

/// Capability flags observed by the pickers lane from discovery / RPC errors.
///
/// Defaults to `true` for modern engines; individual flags turn `false` if discovery
/// reports a missing method/topic/field or an RPC returns method-not-found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickerCapabilities {
    pub private_supported: bool,
    pub endless_supported: bool,
    pub log_supported: bool,
    pub profiles_supported: bool,
    pub profile_measure_supported: bool,
    pub project_create_supported: bool,
    pub projects_list_supported: bool,
    pub list_acp_supported: bool,
    pub engine_call_supported: bool,
    pub path_complete_supported: bool,
    pub sessions_sync_supported: bool,
    pub mesh_status_supported: bool,
    pub memory_defaults_supported: bool,
    pub title_model_supported: bool,
}

impl Default for PickerCapabilities {
    fn default() -> Self {
        Self {
            private_supported: true,
            endless_supported: true,
            log_supported: true,
            profiles_supported: true,
            profile_measure_supported: true,
            project_create_supported: true,
            projects_list_supported: true,
            list_acp_supported: true,
            engine_call_supported: true,
            path_complete_supported: true,
            sessions_sync_supported: true,
            mesh_status_supported: true,
            memory_defaults_supported: true,
            title_model_supported: true,
        }
    }
}

impl PickerCapabilities {
    /// Check whether a `Requirements` bundle is satisfied by the currently known engine capabilities.
    pub fn supports(&self, req: &Requirements) -> bool {
        if req == &PRIVATE_REQUIREMENTS {
            return self.private_supported;
        }
        if req == &ENDLESS_REQUIREMENTS {
            return self.endless_supported;
        }
        if req == &LOG_REQUIREMENTS {
            return self.log_supported;
        }
        for m in req.methods {
            let ok = match *m {
                "profiles_list" => self.profiles_supported,
                "profile_measure" => self.profile_measure_supported,
                "project_create" => self.project_create_supported,
                "projects_list" => self.projects_list_supported,
                "list_acp" => self.list_acp_supported,
                "engine_call" => self.engine_call_supported,
                "path_complete" => self.path_complete_supported,
                "sessions_sync" => self.sessions_sync_supported,
                "mesh_status" => self.mesh_status_supported,
                "memory_defaults_get" => self.memory_defaults_supported,
                "endless_settings_get" => self.endless_supported,
                "title_model" => self.title_model_supported,
                _ => true,
            };
            if !ok {
                return false;
            }
        }
        true
    }
}
