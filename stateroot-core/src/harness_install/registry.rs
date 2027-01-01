//! Native integration adapters (hooks/MCP/instruction writers).
//!
//! Harness identity, aliases, detection markers, skills, projection policy,
//! and delegation are authoritative in
//! `contracts/stateroot_harness_registry.v1.json`. This table contains only
//! executable native integration details that cannot be represented as generic
//! data (format-specific merge/render behavior).

use std::path::{Path, PathBuf};

/// MCP config file shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpShape {
    /// Top-level `mcpServers` object (claude, cursor, kimi*).
    McpServersJson,
    /// Top-level `servers` object (vscode-copilot — NOTE: not `mcpServers`).
    ServersJson,
    /// YAML `mcp_servers` mapping (hermes `~/.hermes/config.yaml`; setup
    /// writes MCP server defs there as a dict — `hermes_cli/config.py`).
    YamlMcpServers,
    /// Cordis entry-list YAML (DSH `$DSH_HOME/cordis.patch.yml`): one
    /// `- insert: [{id, name, config}]` patch entry per server, loaded as an
    /// `@deepseek-ai/dsh-mcp-client` plugin instance (stdio or streamable-http).
    CordisPatch,
    /// OpenClaw: nested `mcp.servers` inside the shared `openclaw.json`
    /// (same file as plugins/hooks/gateway, so writes are surgical).
    OpenClawMcpServers,
    /// OpenCode V1-compatible `mcp` or native V2 `mcp.servers`.
    OpenCode,
}

/// One MCP registration target.
#[derive(Debug, Clone, Copy)]
pub struct McpTarget {
    /// Home-relative config file.
    pub path: &'static str,
    /// File shape.
    pub shape: McpShape,
}

/// Native lifecycle-hook config format (ai-memory shapes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookFormat {
    /// `"E": [{"matcher": "", "hooks": [{"type": "command", "command": "…"}]}]`
    /// (claude-code, codex, gemini-cli, grok, devin).
    NestedJson,
    /// `"e": [{"type": "command", "command": "…", "matcher": ""}]` with a
    /// top-level `version: 1` sibling (cursor).
    FlatJson,
    /// `[[hooks]]` entries `{event, command}` inside config.toml (kimi-code, kimi).
    TomlHooks,
    /// `{"enabled": true, "hooks": [{"id", "name", "event", "command", "args", "enabled"}]}`
    /// — exec form with JSON payload on stdin (zero).
    ZeroExecJson,
    /// Named-groups `{"stateroot": {<events>}}`: tool events nested, lifecycle
    /// events flat handler list (antigravity).
    NamedGroupsJson,
    /// Generated native plugin package (openclaw).
    NativePlugin,
    /// `{"version": 1, "hooks": {"Event": [{"type": "command", "command": …,
    /// "timeout": N}]}}` — one file per integration in a hooks directory,
    /// PascalCase events, NO `matcher` field (Copilot CLI honors `matcher`
    /// only on filterable events; VS Code parses the same file).
    /// (vscode-copilot: `~/.copilot/hooks/stateroot.json`.)
    CopilotJson,
    /// `hooks: {<event>: [{command: "…"}]}` inside the harness's own YAML
    /// config (hermes `~/.hermes/config.yaml` shell hooks — the file also
    /// carries `mcp_servers` and operator settings; merge, never replace).
    YamlHooks,
    /// Generated cordis plugin file + one `- insert: [{id, name}]` entry in
    /// the DSH home-level patch (`$DSH_HOME/cordis.patch.yml`). DSH has no
    /// hook config: a plugin subscribes to `agent/pre-step`, `tools/result`,
    /// `agent/turn-stopping`, `compaction/end` and `session/disposed`, and
    /// shells `stateroot hook …` per boundary.
    CordisPlugin,
    /// Command Code `settings.json`: nested `{"hooks": {"Event": [{hooks: […]}]}}`
    /// with **no `matcher` key at all** and a per-event `timeout` (Command
    /// Code's `matcher` never matches on `SessionStart`/`Stop`, and an omitted
    /// matcher is what matches every tool).
    CommandCodeJson,
}

/// One hook target: home-relative file (or directory for plugins).
#[derive(Debug, Clone, Copy)]
pub struct HookTarget {
    /// Home-relative path of the hook config (or plugin directory).
    pub path: &'static str,
    /// Config format.
    pub format: HookFormat,
}

/// Whether this harness can inject identity into the model automatically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryTier {
    /// Session-start and/or first-prompt injects identity into model context.
    Automatic,
    /// No verified injection channel — instruction file and/or MCP pull only.
    Degraded,
}

/// Per-harness policy for getting identity onto the first usable prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DigestDeliveryPolicy {
    /// Canonical event that is supposed to inject first (`session_start` or
    /// `user_prompt_submit`). Empty when the harness cannot inject.
    pub primary_event: &'static str,
    /// Print digest on `session_start` (side effects still always run).
    pub session_start_prints: bool,
    /// Count a `session_start` print as delivered. False when that stdout is
    /// discarded by the harness (Cursor, Kimi Code, OpenClaw, McpPull).
    pub session_start_marks: bool,
    /// Print digest on `user_prompt_submit` when the session is still unmarked
    /// (or this event *is* the primary injection channel).
    pub prompt_submit_injects: bool,
    /// Honest capability tier.
    pub tier: DeliveryTier,
    /// Short note for doctor/install.
    pub note: &'static str,
}

impl DigestDeliveryPolicy {
    /// Policy for a canonical adapter id. Unknown ids are degraded.
    pub fn for_id(id: &str) -> Self {
        match id {
            "claude-code" | "codex" | "kimi" | "codebuddy" | "devin" | "chatgpt-work" | "workbuddy" | "claude-cowork" => Self {
                primary_event: "session_start",
                session_start_prints: true,
                session_start_marks: true,
                prompt_submit_injects: true,
                tier: DeliveryTier::Automatic,
                note: "session-start inject; first prompt retries if that missed",
            },
            "cursor" => Self {
                primary_event: "session_start",
                session_start_prints: true,
                session_start_marks: true,
                // Cursor's beforeSubmitPrompt is continue-only (no
                // additional_context) — prompt submits are capture-only.
                // postToolUse provides the post-compaction/fallback channel.
                prompt_submit_injects: false,
                tier: DeliveryTier::Automatic,
                note: "session-start inject; postToolUse restores identity after compaction",
            },
            "gemini-cli" => Self {
                primary_event: "session_start",
                session_start_prints: true,
                session_start_marks: true,
                prompt_submit_injects: false,
                tier: DeliveryTier::Automatic,
                note: "session-start inject; no prompt-submit fallback on this harness",
            },
            "antigravity" => Self {
                primary_event: "session_start",
                session_start_prints: true,
                session_start_marks: true,
                prompt_submit_injects: false,
                tier: DeliveryTier::Automatic,
                note: "SessionStart injects via the injectSteps envelope; first PreInvocation covers hosts that never fire SessionStart",
            },
            "kimi-code" | "kimi-work" => Self {
                primary_event: "user_prompt_submit",
                session_start_prints: false,
                session_start_marks: false,
                prompt_submit_injects: true,
                tier: DeliveryTier::Automatic,
                note: "SessionStart stdout is discarded; identity rides UserPromptSubmit",
            },
            "openclaw" => Self {
                primary_event: "user_prompt_submit",
                // The plugin discards session-start stdout outright, so a
                // print there can only burn the digest build for nothing.
                session_start_prints: false,
                session_start_marks: false,
                prompt_submit_injects: true,
                tier: DeliveryTier::Automatic,
                note: "before_prompt_build prepends the digest; the plugin sends the host/launch working directory and session key",
            },
            "grok" => Self {
                primary_event: "session_start",
                session_start_prints: true,
                session_start_marks: false,
                prompt_submit_injects: true,
                tier: DeliveryTier::Automatic,
                note: "McpPull session-start is unreliable; first prompt retries",
            },
            "opencode" => Self {
                primary_event: "user_prompt_submit",
                session_start_prints: false,
                session_start_marks: false,
                prompt_submit_injects: true,
                tier: DeliveryTier::Automatic,
                note: "the installed OpenCode plugin delivers on prompt hooks; verify in a fresh session",
            },
            "omp" => Self {
                primary_event: "user_prompt_submit",
                session_start_prints: true,
                session_start_marks: false,
                prompt_submit_injects: true,
                tier: DeliveryTier::Automatic,
                note: "generated plugin consumes hook stdout on the first prompt",
            },
            "pi" => Self {
                primary_event: "user_prompt_submit",
                session_start_prints: true,
                session_start_marks: false,
                prompt_submit_injects: true,
                tier: DeliveryTier::Automatic,
                note: "before_agent_start injects a session message on the first prompt",
            },
            "zero" => Self {
                primary_event: "session_start",
                session_start_prints: true,
                session_start_marks: false,
                prompt_submit_injects: false,
                tier: DeliveryTier::Degraded,
                note: "no verified prompt injection; run `stateroot resume` if identity is missing",
            },
            "hermes" => Self {
                primary_event: "user_prompt_submit",
                // on_session_start fires only for brand-new sessions and its
                // stdout is parsed but the return is dropped (observer); it
                // prints so the session-start path (federation syncs) runs.
                session_start_prints: true,
                session_start_marks: false,
                // pre_llm_call fires every turn; its {"context": …} stdout is
                // injected into the turn's user message — the real channel.
                prompt_submit_injects: true,
                tier: DeliveryTier::Automatic,
                note: "pre_llm_call injects the digest into the user message; hermes gates shell hooks behind one-time consent",
            },
            "vscode-copilot" => Self {
                primary_event: "session_start",
                session_start_prints: true,
                session_start_marks: true,
                // Copilot drops command-hook output on UserPromptSubmit
                // (CLI) and the IDE does not inject there — capture-only.
                prompt_submit_injects: false,
                tier: DeliveryTier::Automatic,
                note: "session-start inject via additionalContext; one ~/.copilot/hooks file serves VS Code + Copilot CLI",
            },
            "dsh" => Self {
                primary_event: "session_start",
                session_start_prints: true,
                session_start_marks: true,
                prompt_submit_injects: true,
                tier: DeliveryTier::Automatic,
                note: "generated cordis plugin injects the digest via agent/pre-step; the first prompt covers a plugin that mounted late",
            },
            "commandcode" => Self {
                primary_event: "session_start",
                session_start_prints: true,
                session_start_marks: true,
                // Command Code has no UserPromptSubmit hook event; compaction
                // recovery rides the PostToolUse additionalContext channel.
                prompt_submit_injects: false,
                tier: DeliveryTier::Automatic,
                note: "session-start inject; postToolUse restores identity after compaction",
            },
            "dot" => Self {
                primary_event: "", session_start_prints: false, session_start_marks: false,
                prompt_submit_injects: false, tier: DeliveryTier::Degraded,
                note: "full CLI and local skill via connected computer; explicit resume/handoff; cloud orchestration does not load local command hooks",
            },
            "crush" => Self {
                primary_event: "",
                session_start_prints: false,
                session_start_marks: false,
                prompt_submit_injects: false,
                tier: DeliveryTier::Degraded,
                note: "instruction-file protocol only; run `stateroot resume` at session start",
            },
            _ => Self {
                primary_event: "",
                session_start_prints: false,
                session_start_marks: false,
                prompt_submit_injects: false,
                tier: DeliveryTier::Degraded,
                note: "no verified injection channel",
            },
        }
    }
}

/// How resume content reaches the model for this harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Injection {
    /// `hookSpecificOutput.additionalContext` JSON envelope on stdout
    /// (claude-code, codex, devin).
    StdoutJson,
    /// Cursor native hooks: `{ "additional_context": "…" }` on stdout.
    CursorJson,
    /// Agent Plugins 1.1 additional_context with root-session semantics.
    PortableJson,
    /// Antigravity native hooks: `{"injectSteps": [{"systemMessage":
    /// {"systemMessage": "…"}}]}` on stdout — the documented SessionStart /
    /// PreInvocation injection envelope (antigravity.google/docs/hooks).
    AntigravityJson,
    /// Plain text on stdout (gemini-cli, kimi).
    StdoutText,
    /// Stdout is discarded on SessionStart; resume fires on UserPromptSubmit
    /// (kimi-code).
    UserPromptSubmit,
    /// Harness/plugin pulls digest: hook still prints stdout for capture
    /// (openclaw, grok, zero).
    McpPull,
    /// `{"context": "…"}` JSON envelope on stdout, injected into the turn's
    /// user message by the harness (hermes `pre_llm_call`).
    ContextJson,
    /// No hook stdout channel — instruction file carries the digest protocol
    /// (vscode-copilot, crush).
    None,
}

/// Event-support bitflags.
pub mod event_support {
    /// Session start.
    pub const SESSION_START: u32 = 1 << 0;
    /// User prompt submit.
    pub const USER_PROMPT_SUBMIT: u32 = 1 << 1;
    /// Post tool use.
    pub const POST_TOOL_USE: u32 = 1 << 2;
    /// Tool failure.
    pub const TOOL_FAILURE: u32 = 1 << 3;
    /// Pre-compact.
    pub const PRE_COMPACT: u32 = 1 << 4;
    /// Stop.
    pub const STOP: u32 = 1 << 5;
    /// Session end.
    pub const SESSION_END: u32 = 1 << 6;
    /// Subagent boundaries.
    pub const SUBAGENT: u32 = 1 << 7;
    /// All of the above.
    pub const ALL: u32 = (1 << 8) - 1;
}

/// Registry tier (install completeness).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    /// Full: block + MCP + native hooks.
    A,
    /// Registry row now; generated TS plugin installer in P2.
    B,
    /// Explicit CLI/skill integration or managed-only platform.
    C,
}

/// One harness-specific native integration adapter.
#[derive(Debug, Clone, Copy)]
pub struct HarnessQuirk {
    /// Canonical id (`claude-code`, `kimi-code`, …).
    pub id: &'static str,
    /// Display name.
    pub display: &'static str,
    /// Tier.
    pub tier: Tier,
    /// Home-relative detect markers (any hit = present).
    pub detect: &'static [&'static str],
    /// Binary/command names probed on PATH for detection (any hit = binary
    /// present). Cross-checked against ai-memory's install surface
    /// (`ai-memory-cli/src/cli.rs` — antigravity's `agy` alias included).
    pub detect_cmds: &'static [&'static str],
    /// Global instruction file for the one-agent block (home-relative).
    pub instruction_file: Option<&'static str>,
    /// MCP registration target.
    pub mcp: Option<McpTarget>,
    /// Native hook target.
    pub hooks: Option<HookTarget>,
    /// Resume injection channel.
    pub injection: Injection,
    /// Harness injects hook stdout into the post-compaction context (Claude
    /// Code pattern): `pre_compact`/`post_compaction` checkpoints ALSO print
    /// the bounded hook digest so state is re-injected at compaction time.
    pub compact_injection: bool,
    /// Event support bitflags.
    pub events: u32,
    /// Legacy CLI id for the pre-registry harnesses (compat projection).
    pub legacy_id: Option<&'static str>,
    /// Harness-native event vocabulary: `(harness_event, canonical_event)`.
    pub event_map: &'static [(&'static str, &'static str)],
}

impl HarnessQuirk {
    /// Identity/resume delivery policy for this adapter.
    pub fn delivery(&self) -> DigestDeliveryPolicy {
        DigestDeliveryPolicy::for_id(self.id)
    }
}

use event_support as es;

/// Claude-Code event vocabulary (12 events; codex/gemini/devin/grok vary).
///
/// `PostToolUseFailure` and `PostCompact` (Claude Code 2.1.x) target canonicals
/// that already existed, so they add capture with no new dispatch code.
/// `StopFailure` (2.1.78+) is a turn that ended on an API error: it maps to its
/// own `stop_failure` canonical, never to `stop`, because the finalize/seal
/// pipeline keys on `stop` and would seal an errored turn as a clean boundary.
const CLAUDE_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session_start"),
    ("UserPromptSubmit", "user_prompt_submit"),
    ("PreToolUse", "pre_tool_use"),
    ("PostToolUse", "post_tool_use"),
    ("PostToolUseFailure", "tool_failure"),
    ("PreCompact", "pre_compact"),
    ("PostCompact", "post_compaction"),
    ("Stop", "stop"),
    ("StopFailure", "stop_failure"),
    ("SessionEnd", "session_end"),
    ("SubagentStart", "subagent_start"),
    ("SubagentStop", "subagent_stop"),
];

const CODEX_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session_start"),
    ("UserPromptSubmit", "user_prompt_submit"),
    ("PreToolUse", "pre_tool_use"),
    ("PostToolUse", "post_tool_use"),
    ("PreCompact", "pre_compact"),
    ("Stop", "stop"),
];

const CURSOR_EVENTS: &[(&str, &str)] = &[
    ("sessionStart", "session_start"),
    ("sessionEnd", "session_end"),
    ("beforeSubmitPrompt", "user_prompt_submit"),
    ("preToolUse", "pre_tool_use"),
    ("postToolUse", "post_tool_use"),
    ("postToolUseFailure", "tool_failure"),
    ("preCompact", "pre_compact"),
    ("stop", "stop"),
];

const GEMINI_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session_start"),
    ("SessionEnd", "session_end"),
    ("BeforeTool", "pre_tool_use"),
    ("AfterTool", "post_tool_use"),
    ("PreCompress", "pre_compact"),
];

const KIMI_CODE_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session_start"),
    ("UserPromptSubmit", "user_prompt_submit"),
    ("PreToolUse", "pre_tool_use"),
    ("PostToolUse", "post_tool_use"),
    ("PostToolUseFailure", "tool_failure"),
    ("PreCompact", "pre_compact"),
    ("PostCompact", "post_compaction"),
    ("Stop", "stop"),
    ("SessionEnd", "session_end"),
];

/// CodeBuddy CLI hooks v1.16+ (beta): Claude-Code-shaped event vocabulary and
/// payload (`session_id`, `cwd`, `hook_event_name`, `transcript_path`), with
/// an observational post-compaction event on top.
const CODEBUDDY_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session_start"),
    ("SessionEnd", "session_end"),
    ("UserPromptSubmit", "user_prompt_submit"),
    ("PreToolUse", "pre_tool_use"),
    ("PostToolUse", "post_tool_use"),
    ("PostToolUseFailure", "tool_failure"),
    ("PreCompact", "pre_compact"),
    ("PostCompact", "post_compaction"),
    ("Stop", "stop"),
    ("SubagentStart", "subagent_start"),
    ("SubagentStop", "subagent_stop"),
];

const DEVIN_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session_start"),
    ("UserPromptSubmit", "user_prompt_submit"),
    ("PreToolUse", "pre_tool_use"),
    ("PostToolUse", "post_tool_use"),
    ("PostCompaction", "post_compaction"),
    ("Stop", "stop"),
    ("SessionEnd", "session_end"),
];

/// Grok shares the Claude-Code payload shape but is pinned to the nine events
/// we have verified there. Deliberately an explicit copy, not an alias of
/// `CLAUDE_EVENTS`: adding a Claude event must not silently register a hook
/// key Grok may not implement.
const GROK_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session_start"),
    ("UserPromptSubmit", "user_prompt_submit"),
    ("PreToolUse", "pre_tool_use"),
    ("PostToolUse", "post_tool_use"),
    ("PreCompact", "pre_compact"),
    ("Stop", "stop"),
    ("SessionEnd", "session_end"),
    ("SubagentStart", "subagent_start"),
    ("SubagentStop", "subagent_stop"),
];

/// Command Code settings.json hooks: four events only (`SessionStart`,
/// `PreToolUse`, `PostToolUse`, `Stop`). There is no UserPromptSubmit,
/// PreCompact, SessionEnd or subagent hook — never register a dead event.
/// Payload and `hookSpecificOutput.additionalContext` are Claude-shaped.
const COMMANDCODE_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session_start"),
    ("PreToolUse", "pre_tool_use"),
    ("PostToolUse", "post_tool_use"),
    ("Stop", "stop"),
];

/// Hermes shell-hook events (`agent/shell_hooks.py` + the plugin-hook
/// catalog): `on_session_end` fires at EVERY turn finalization (a turn
/// checkpoint, canonical `stop`); `on_session_finalize` is the real session
/// teardown (canonical `session_end`). `pre_llm_call` fires once per turn and
/// is the context-injection channel (canonical `user_prompt_submit`).
/// `on_session_reset` is deliberately unmapped: its `session_id` is the NEW
/// session (the old one already finalized with old/new ids in `extra`).
const HERMES_EVENTS: &[(&str, &str)] = &[
    ("on_session_start", "session_start"),
    ("pre_llm_call", "user_prompt_submit"),
    ("pre_tool_call", "pre_tool_use"),
    ("post_tool_call", "post_tool_use"),
    ("post_compaction", "post_compaction"),
    ("on_session_end", "stop"),
    ("on_session_finalize", "session_end"),
    ("subagent_start", "subagent_start"),
    ("subagent_stop", "subagent_stop"),
];

const ZERO_EVENTS: &[(&str, &str)] = &[
    ("sessionStart", "session_start"),
    ("sessionEnd", "session_end"),
    ("beforeTool", "pre_tool_use"),
    ("afterTool", "post_tool_use"),
    ("specialistStart", "subagent_start"),
    ("specialistStop", "subagent_stop"),
];

const ANTIGRAVITY_EVENTS: &[(&str, &str)] = &[
    // SessionStart is the real session boundary (fires once per conversation,
    // before the first model invocation). PreInvocation fires before EVERY
    // model call — hook.rs treats invocationNum 0/absent as the start and
    // gates later PreInvocations by per-conversation delivery state, so a
    // first-seen conversation still delivers once at any invocation number.
    ("SessionStart", "session_start"),
    ("PreInvocation", "session_start"),
    ("PreToolUse", "pre_tool_use"),
    ("PostToolUse", "post_tool_use"),
    ("Stop", "stop"),
];

const OPENCLAW_EVENTS: &[(&str, &str)] = &[
    // Real OpenClaw typed hook names (api.on) → stateroot canonical events.
    // Invented camelCase names (sessionStart, postToolUse, …) are NOT valid.
    ("session_start", "session_start"),
    ("session_end", "session_end"),
    ("before_prompt_build", "user_prompt_submit"),
    ("after_tool_call", "post_tool_use"),
    ("before_compaction", "pre_compact"),
    // after_compaction is observe-only in the host, so it arms the next
    // prompt rather than injecting here (`compact_injection` stays false).
    ("after_compaction", "post_compaction"),
    ("agent_end", "stop"),
    ("subagent_spawned", "subagent_start"),
    ("subagent_ended", "subagent_stop"),
];

const TIER_B_EVENTS: &[(&str, &str)] = &[
    ("session_start", "session_start"),
    ("user_prompt_submit", "user_prompt_submit"),
    ("post_tool_use", "post_tool_use"),
    ("pre_compact", "pre_compact"),
    ("stop", "stop"),
    ("session_end", "session_end"),
];

/// Pi 0.84 extension events (`packages/coding-agent` `ExtensionAPI.on`).
/// `session_start` is void for model context; identity rides `before_agent_start`.
/// Copilot (VS Code agent + Copilot CLI): PascalCase events; no PostCompact
/// or PreToolUse on purpose (see the quirk's hooks note).
const COPILOT_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session_start"),
    ("UserPromptSubmit", "user_prompt_submit"),
    ("PostToolUse", "post_tool_use"),
    ("PreCompact", "pre_compact"),
    ("Stop", "stop"),
    ("SessionEnd", "session_end"),
];

const PI_EVENTS: &[(&str, &str)] = &[
    ("session_start", "session_start"),
    ("before_agent_start", "user_prompt_submit"),
    ("user_prompt_submit", "user_prompt_submit"),
    ("tool_call", "pre_tool_use"),
    ("pre_tool_use", "pre_tool_use"),
    ("tool_result", "post_tool_use"),
    ("post_tool_use", "post_tool_use"),
    ("session_before_compact", "pre_compact"),
    ("pre_compact", "pre_compact"),
    ("session_compact", "post_compaction"),
    ("agent_end", "stop"),
    ("stop", "stop"),
    ("session_shutdown", "session_end"),
    ("session_end", "session_end"),
];

/// DeepSeek Harness (DSH): the generated cordis plugin observes these native
/// events and forwards the canonical boundary to `stateroot hook`. Identity
/// delivery is synthesized on `agent/pre-step` with the canonical
/// `session_start` / `user_prompt_submit` names (DSH has no SessionStart hook
/// event of its own).
const DSH_EVENTS: &[(&str, &str)] = &[
    ("session/created", "session_start"),
    ("tools/result", "post_tool_use"),
    ("agent/turn-stopping", "stop"),
    ("compaction/end", "post_compaction"),
    ("session/disposed", "session_end"),
];

/// Native hook/MCP adapters. This is deliberately not the harness registry;
/// see `skill_federation::load_registry()` for the shared contract.
pub const ADAPTERS: &[HarnessQuirk] = &[
    HarnessQuirk {
        id: "chatgpt-work",
        display: "ChatGPT Work",
        tier: Tier::C,
        detect: &[
            "AppData/Local/Packages/OpenAI.Codex_2p2nqsd0c76g0",
            "Library/Application Support/Codex",
        ],
        detect_cmds: &[],
        instruction_file: None,
        mcp: None,
        hooks: None,
        injection: Injection::StdoutJson,
        compact_injection: false,
        events: es::ALL,
        legacy_id: None,
        event_map: CODEX_EVENTS,
    },
    HarnessQuirk {
        id: "workbuddy",
        display: "WorkBuddy AI",
        tier: Tier::A,
        detect: &[
            ".workbuddy-ai",
            ".workbuddy/settings.json",
            "AppData/Local/Programs/WorkBuddyAI/versions",
            "AppData/Local/Programs/WorkBuddy/WorkBuddy.exe",
        ],
        detect_cmds: &[],
        instruction_file: Some(".workbuddy-ai/CODEBUDDY.md"),
        mcp: Some(McpTarget {
            path: ".workbuddy-ai/mcp.json",
            shape: McpShape::McpServersJson,
        }),
        hooks: Some(HookTarget {
            path: ".workbuddy-ai/settings.json",
            format: HookFormat::NestedJson,
        }),
        injection: Injection::StdoutJson,
        compact_injection: true,
        events: es::ALL,
        legacy_id: None,
        event_map: CODEBUDDY_EVENTS,
    },
    HarnessQuirk {
        id: "kimi-work",
        display: "Kimi Work",
        tier: Tier::C,
        detect: &[
            "AppData/Roaming/kimi-desktop/daimon-share",
            "Library/Application Support/kimi-desktop/daimon-share",
        ],
        detect_cmds: &[],
        instruction_file: None,
        mcp: None,
        hooks: None,
        injection: Injection::UserPromptSubmit,
        compact_injection: true,
        events: es::ALL,
        legacy_id: None,
        event_map: KIMI_CODE_EVENTS,
    },
    HarnessQuirk {
        id: "claude-cowork",
        display: "Claude Cowork",
        tier: Tier::C,
        detect: &[
            "AppData/Roaming/Claude/local-agent-mode-sessions",
            "Library/Application Support/Claude/local-agent-mode-sessions",
        ],
        detect_cmds: &[],
        instruction_file: None,
        mcp: None,
        hooks: None,
        injection: Injection::StdoutJson,
        compact_injection: true,
        events: es::ALL,
        legacy_id: None,
        event_map: CLAUDE_EVENTS,
    },
    HarnessQuirk {
        id: "dot",
        display: "ChatGPT Dot",
        tier: Tier::C,
        // Evidence of configured local skill delivery, not a claim of a running dot.
        detect: &[".agents/skills/stateroot-dot"],
        detect_cmds: &[],
        instruction_file: None,
        mcp: None,
        hooks: None,
        injection: Injection::None,
        compact_injection: false,
        events: 0,
        legacy_id: None,
        event_map: &[],
    },
    HarnessQuirk {
        id: "claude-code",
        display: "Claude Code",
        tier: Tier::A,
        detect: &[".claude", ".claude.json"],
        detect_cmds: &["claude"],
        instruction_file: Some(".claude/CLAUDE.md"),
        mcp: Some(McpTarget {
            path: ".claude.json",
            shape: McpShape::McpServersJson,
        }),
        hooks: Some(HookTarget {
            path: ".claude/settings.json",
            format: HookFormat::NestedJson,
        }),
        injection: Injection::StdoutJson,
        compact_injection: true,
        events: es::ALL,
        legacy_id: Some("claude"),
        event_map: CLAUDE_EVENTS,
    },
    HarnessQuirk {
        id: "codex",
        display: "Codex",
        tier: Tier::A,
        detect: &[".codex"],
        detect_cmds: &["codex"],
        instruction_file: Some(".codex/AGENTS.md"),
        mcp: None,
        hooks: Some(HookTarget {
            path: ".codex/hooks.json",
            format: HookFormat::NestedJson,
        }),
        injection: Injection::StdoutJson,
        compact_injection: false,
        events: es::ALL & !es::SESSION_END,
        legacy_id: Some("codex"),
        event_map: CODEX_EVENTS,
    },
    HarnessQuirk {
        id: "cursor",
        display: "Cursor",
        tier: Tier::A,
        detect: &[".cursor"],
        detect_cmds: &["cursor"],
        instruction_file: Some(".cursor/AGENTS.md"),
        mcp: Some(McpTarget {
            path: ".cursor/mcp.json",
            shape: McpShape::McpServersJson,
        }),
        hooks: Some(HookTarget {
            path: ".cursor/hooks.json",
            format: HookFormat::FlatJson,
        }),
        injection: Injection::CursorJson,
        compact_injection: false,
        events: es::ALL,
        legacy_id: Some("cursor"),
        event_map: CURSOR_EVENTS,
    },
    HarnessQuirk {
        id: "gemini-cli",
        display: "Gemini CLI",
        tier: Tier::A,
        detect: &[".gemini"],
        detect_cmds: &["gemini"],
        instruction_file: Some(".gemini/GEMINI.md"),
        mcp: None,
        hooks: Some(HookTarget {
            path: ".gemini/settings.json",
            format: HookFormat::NestedJson,
        }),
        injection: Injection::StdoutText,
        compact_injection: false,
        events: es::ALL & !es::STOP & !es::SUBAGENT,
        legacy_id: Some("gemini"),
        event_map: GEMINI_EVENTS,
    },
    HarnessQuirk {
        id: "kimi-code",
        display: "Kimi Code",
        tier: Tier::A,
        detect: &[".kimi-code"],
        detect_cmds: &["kimi"],
        instruction_file: None,
        mcp: Some(McpTarget {
            path: ".kimi-code/mcp.json",
            shape: McpShape::McpServersJson,
        }),
        hooks: Some(HookTarget {
            path: ".kimi-code/config.toml",
            format: HookFormat::TomlHooks,
        }),
        injection: Injection::UserPromptSubmit,
        compact_injection: false,
        events: es::ALL,
        legacy_id: Some("kimi-code"),
        event_map: KIMI_CODE_EVENTS,
    },
    HarnessQuirk {
        id: "kimi",
        display: "Kimi",
        tier: Tier::A,
        detect: &[".kimi"],
        detect_cmds: &["kimi"],
        instruction_file: None,
        mcp: Some(McpTarget {
            path: ".kimi/mcp.json",
            shape: McpShape::McpServersJson,
        }),
        hooks: Some(HookTarget {
            path: ".kimi/config.toml",
            format: HookFormat::TomlHooks,
        }),
        injection: Injection::StdoutText,
        compact_injection: false,
        events: es::ALL,
        legacy_id: Some("kimi"),
        event_map: KIMI_CODE_EVENTS,
    },
    HarnessQuirk {
        id: "codebuddy",
        display: "CodeBuddy",
        tier: Tier::A,
        detect: &[
            ".codebuddy",
            "AppData/Local/Programs/CodeBuddy/CodeBuddy.exe",
            "AppData/Local/Programs/CodeBuddy CN/bin/buddycn.cmd",
            "AppData/Local/Programs/CodeBuddyCN/bin/buddycn.cmd",
        ],
        detect_cmds: &["codebuddy", "codebuddy-code", "cbc", "buddycn", "buddy"],
        instruction_file: Some(".codebuddy/CODEBUDDY.md"),
        mcp: Some(McpTarget {
            path: ".codebuddy/.mcp.json",
            shape: McpShape::McpServersJson,
        }),
        hooks: Some(HookTarget {
            path: ".codebuddy/settings.json",
            format: HookFormat::NestedJson,
        }),
        injection: Injection::StdoutJson,
        compact_injection: true,
        events: es::ALL,
        legacy_id: None,
        event_map: CODEBUDDY_EVENTS,
    },
    HarnessQuirk {
        id: "devin",
        display: "Devin CLI",
        tier: Tier::A,
        detect: &[".devin"],
        detect_cmds: &["devin"],
        instruction_file: None,
        mcp: None,
        hooks: Some(HookTarget {
            path: ".devin/hooks.v1.json",
            format: HookFormat::NestedJson,
        }),
        injection: Injection::StdoutJson,
        compact_injection: false,
        events: es::ALL & !es::SUBAGENT & !es::PRE_COMPACT,
        legacy_id: None,
        event_map: DEVIN_EVENTS,
    },
    HarnessQuirk {
        id: "openclaw",
        display: "OpenClaw",
        tier: Tier::A,
        detect: &[".openclaw"],
        detect_cmds: &["openclaw"],
        instruction_file: None,
        mcp: Some(McpTarget {
            path: ".openclaw/openclaw.json",
            shape: McpShape::OpenClawMcpServers,
        }),
        hooks: Some(HookTarget {
            // OpenClaw discovers global plugins from ~/.openclaw/extensions/
            // (NOT plugins/ — that path is invisible to the loader).
            path: ".openclaw/extensions/stateroot",
            format: HookFormat::NativePlugin,
        }),
        injection: Injection::McpPull,
        compact_injection: false,
        events: es::ALL,
        legacy_id: None,
        event_map: OPENCLAW_EVENTS,
    },
    HarnessQuirk {
        id: "grok",
        display: "Grok Build CLI",
        tier: Tier::A,
        detect: &[".grok"],
        detect_cmds: &["grok"],
        instruction_file: None,
        mcp: None,
        hooks: Some(HookTarget {
            path: ".grok/hooks/stateroot.json",
            format: HookFormat::NestedJson,
        }),
        injection: Injection::McpPull,
        compact_injection: false,
        events: es::ALL,
        legacy_id: None,
        event_map: GROK_EVENTS,
    },
    HarnessQuirk {
        id: "zero",
        display: "Zero",
        tier: Tier::A,
        detect: &[".config/zero"],
        detect_cmds: &["zero"],
        instruction_file: None,
        mcp: None,
        hooks: Some(HookTarget {
            path: ".config/zero/hooks.json",
            format: HookFormat::ZeroExecJson,
        }),
        injection: Injection::McpPull,
        compact_injection: false,
        events: es::ALL & !es::USER_PROMPT_SUBMIT & !es::PRE_COMPACT,
        legacy_id: None,
        event_map: ZERO_EVENTS,
    },
    HarnessQuirk {
        id: "antigravity",
        display: "Antigravity CLI",
        tier: Tier::A,
        detect: &[".gemini/config"],
        detect_cmds: &["antigravity", "agy"],
        instruction_file: None,
        mcp: None,
        hooks: Some(HookTarget {
            path: ".gemini/config/hooks.json",
            format: HookFormat::NamedGroupsJson,
        }),
        injection: Injection::AntigravityJson,
        compact_injection: false,
        events: es::ALL
            & !es::SUBAGENT
            & !es::SESSION_END
            & !es::PRE_COMPACT
            & !es::USER_PROMPT_SUBMIT,
        legacy_id: None,
        event_map: ANTIGRAVITY_EVENTS,
    },
    HarnessQuirk {
        id: "opencode",
        display: "OpenCode",
        tier: Tier::B,
        detect: &[".config/opencode"],
        detect_cmds: &["opencode"],
        instruction_file: Some(".config/opencode/AGENTS.md"),
        mcp: Some(McpTarget {
            path: ".config/opencode/opencode.json",
            shape: McpShape::OpenCode,
        }),
        hooks: None,
        injection: Injection::StdoutText,
        compact_injection: false,
        events: es::ALL,
        legacy_id: None,
        event_map: &[],
    },
    HarnessQuirk {
        id: "omp",
        display: "omp",
        tier: Tier::B,
        detect: &[".omp"],
        detect_cmds: &["omp"],
        instruction_file: None,
        mcp: None,
        hooks: None,
        injection: Injection::StdoutText,
        compact_injection: false,
        events: es::ALL,
        legacy_id: None,
        event_map: TIER_B_EVENTS,
    },
    HarnessQuirk {
        id: "pi",
        display: "pi",
        tier: Tier::B,
        detect: &[".pi/agent", ".pi"],
        detect_cmds: &["pi"],
        instruction_file: None,
        mcp: None,
        hooks: None,
        injection: Injection::StdoutText,
        compact_injection: false,
        events: es::ALL,
        legacy_id: None,
        event_map: PI_EVENTS,
    },
    HarnessQuirk {
        id: "vscode-copilot",
        display: "VS Code Copilot",
        tier: Tier::A,
        detect: &[".vscode", ".copilot"],
        detect_cmds: &["code", "copilot"],
        instruction_file: Some(".github/copilot-instructions.md"),
        mcp: Some(McpTarget {
            path: ".vscode/mcp.json",
            shape: McpShape::ServersJson,
        }),
        // One PascalCase file at `~/.copilot/hooks/stateroot.json` serves both
        // the VS Code agent (Preview hooks, user scope) and the Copilot CLI
        // (GA hooks). No PreToolUse: Copilot command hooks are fail-closed
        // there, and we must never be able to block a tool call.
        hooks: Some(HookTarget {
            path: ".copilot/hooks/stateroot.json",
            format: HookFormat::CopilotJson,
        }),
        injection: Injection::StdoutJson,
        compact_injection: false,
        events: es::SESSION_START
            | es::USER_PROMPT_SUBMIT
            | es::POST_TOOL_USE
            | es::PRE_COMPACT
            | es::STOP
            | es::SESSION_END,
        legacy_id: None,
        event_map: COPILOT_EVENTS,
    },
    HarnessQuirk {
        id: "crush",
        display: "Crush",
        tier: Tier::C,
        detect: &[".config/crush"],
        detect_cmds: &["crush"],
        instruction_file: Some(".config/crush/STATEROOT.md"),
        mcp: None,
        hooks: None,
        injection: Injection::None,
        compact_injection: false,
        events: 0,
        legacy_id: None,
        event_map: &[],
    },
    HarnessQuirk {
        id: "hermes",
        display: "Hermes Agent",
        tier: Tier::A,
        detect: &[".hermes"],
        detect_cmds: &["hermes"],
        // SOUL.md is the hermes persona file (`agent/prompt_builder.py`
        // loads `HERMES_HOME/SOUL.md` at prompt-build time).
        instruction_file: Some(".hermes/SOUL.md"),
        mcp: Some(McpTarget {
            path: ".hermes/config.yaml",
            shape: McpShape::YamlMcpServers,
        }),
        // Native shell hooks merged into the same YAML config (`hooks:` block;
        // `agent/shell_hooks.py`). Hermes gates each (event, command) pair
        // behind its own first-use consent prompt — the installer never sets
        // `hooks_auto_accept` (that choice belongs to the operator).
        hooks: Some(HookTarget {
            path: ".hermes/config.yaml",
            format: HookFormat::YamlHooks,
        }),
        injection: Injection::ContextJson,
        compact_injection: false,
        events: es::SESSION_START
            | es::USER_PROMPT_SUBMIT
            | es::POST_TOOL_USE
            | es::STOP
            | es::SESSION_END
            | es::SUBAGENT,
        legacy_id: None,
        event_map: HERMES_EVENTS,
    },
    HarnessQuirk {
        id: "dsh",
        display: "DeepSeek Harness",
        tier: Tier::A,
        detect: &[".dsh"],
        detect_cmds: &["dsh"],
        // DSH reads user-global AGENTS.md from `$DSH_HOME/AGENTS.md` (and the
        // shared `~/.agents/AGENTS.md`) before workspace files; this is the
        // protocol block and the manual-resume fallback.
        instruction_file: Some(".dsh/AGENTS.md"),
        // Both the MCP server and the hook plugin live in DSH's home-level
        // Cordis patch layer, which applies to every profile.
        mcp: Some(McpTarget {
            path: ".dsh/cordis.patch.yml",
            shape: McpShape::CordisPatch,
        }),
        hooks: Some(HookTarget {
            path: ".dsh/cordis.patch.yml",
            format: HookFormat::CordisPlugin,
        }),
        injection: Injection::McpPull,
        compact_injection: true,
        events: es::SESSION_START
            | es::USER_PROMPT_SUBMIT
            | es::POST_TOOL_USE
            | es::TOOL_FAILURE
            | es::PRE_COMPACT
            | es::STOP
            | es::SESSION_END,
        legacy_id: None,
        event_map: DSH_EVENTS,
    },
    HarnessQuirk {
        id: "commandcode",
        display: "Command Code",
        tier: Tier::A,
        detect: &[".commandcode"],
        // `cmd` is deliberately absent: `where.exe cmd` on Windows resolves the
        // Windows shell, which would read as a false positive on every host.
        detect_cmds: &["command-code", "cmdc"],
        // Command Code reads user memory from `~/.commandcode/AGENTS.md` (and
        // `~/.agents/AGENTS.md`); project memory is `<root>/AGENTS.md` or
        // `.commandcode/AGENTS.md` (first existing wins).
        instruction_file: Some(".commandcode/AGENTS.md"),
        mcp: Some(McpTarget {
            path: ".commandcode/mcp.json",
            shape: McpShape::McpServersJson,
        }),
        // Four real events only (see COMMANDCODE_EVENTS): the settings.json
        // hook shape omits `matcher` because it never matches on
        // SessionStart/Stop and an omitted matcher matches every tool.
        hooks: Some(HookTarget {
            path: ".commandcode/settings.json",
            format: HookFormat::CommandCodeJson,
        }),
        injection: Injection::StdoutJson,
        // No PreCompact hook exists; identity returns through the
        // PostToolUse `additionalContext` channel instead.
        compact_injection: false,
        // There is no PRE_TOOL_USE event bit (pre-tool capture is registered
        // through `event_map`, like Claude Code and CodeBuddy).
        events: es::SESSION_START | es::POST_TOOL_USE | es::STOP,
        legacy_id: None,
        event_map: COMMANDCODE_EVENTS,
    },
];

pub fn is_desktop(id: &str) -> bool {
    matches!(
        id,
        "chatgpt-work" | "workbuddy" | "kimi-work" | "claude-cowork"
    )
}

/// The desktop and CLI use the same Codex configuration. Only a positive
/// origin signal distinguishes Work from ordinary Codex in that profile.
pub fn codex_work() -> bool {
    std::env::var("CODEX_INTERNAL_ORIGINATOR_OVERRIDE").as_deref() == Ok("codex_work_desktop")
}

/// Look up a quirk by canonical id.
pub fn quirk(id: &str) -> Option<&'static HarnessQuirk> {
    ADAPTERS.iter().find(|q| q.id == id)
}

/// Look up a quirk by legacy CLI id (pre-registry ids like `claude`, `gemini`).
pub fn quirk_by_legacy_id(legacy: &str) -> Option<&'static HarnessQuirk> {
    ADAPTERS.iter().find(|q| q.legacy_id == Some(legacy))
}

/// Look up a quirk by any id (canonical first, then legacy).
pub fn quirk_any(id: &str) -> Option<&'static HarnessQuirk> {
    let normalized = crate::skill_federation::normalize_harness(id);
    quirk(id).or_else(|| quirk_by_legacy_id(id)).or_else(|| {
        ADAPTERS.iter().find(|adapter| {
            crate::skill_federation::normalize_harness(adapter.id) == normalized
                || adapter
                    .legacy_id
                    .map(crate::skill_federation::normalize_harness)
                    .as_deref()
                    == Some(normalized.as_str())
        })
    })
}

/// All native integration adapters.
pub fn adapters() -> &'static [HarnessQuirk] {
    ADAPTERS
}

/// Verified transcript reader capability; integration adapter ids remain distinct.
pub fn transcript_reader_id(id: &str) -> Option<&'static str> {
    match crate::skill_federation::normalize_harness(id).as_str() {
        "claude" => Some("claude"),
        "kimi" => Some("kimi"),
        "github_copilot" => Some("copilot"),
        "codex" => Some("codex"),
        "codebuddy" => Some("codebuddy"),
        "commandcode" => Some("commandcode"),
        "cursor" => Some("cursor"),
        "openclaw" => Some("openclaw"),
        "opencode" => Some("opencode"),
        "hermes" => Some("hermes"),
        "pi" => Some("pi"),
        "dsh" => Some("dsh"), // Verified historical format; not an alias for another adapter.
        _ => None,
    }
}

/// Harnesses that surface hook stderr as user-facing warning banners (VS Code
/// Copilot): success-path housekeeping notes (checkpoint recorded, ingest
/// summaries, auto-snap creations) are suppressed there. Failure notes always
/// print.
pub fn quiet_housekeeping(id: &str) -> bool {
    matches!(id, "vscode-copilot")
}

/// User-level custom-agent file target (home-relative) for harnesses whose
/// agent definitions are markdown files (VS Code Copilot: ~/.copilot/agents).
/// The persona as the agent's OWN instructions — a stronger identity channel
/// than hook-injected context.
pub fn agent_file_target(id: &str) -> Option<&'static str> {
    match id {
        "vscode-copilot" => Some(".copilot/agents/StateRoot.agent.md"),
        // Command Code's `~/.commandcode/agents/*.md` are SUBAGENT definitions
        // (`tools` defaults to none), not a main-session persona channel — the
        // one-agent block in `~/.commandcode/AGENTS.md` plus SessionStart
        // injection carry identity there.
        _ => None,
    }
}

/// True when the harness is detected under `home`.
pub fn quirk_detected(home: &Path, quirk: &HarnessQuirk) -> bool {
    super::paths::quirk_detected(home, quirk)
}

/// Cursor can also invoke commands imported from Claude settings. Identify
/// the emitter from its native envelope before interpreting that command.
pub fn cursor_hook_event(payload: &serde_json::Value) -> Option<&str> {
    let version = payload.get("cursor_version")?.as_str()?.trim();
    let event = payload.get("hook_event_name")?.as_str()?.trim();
    let conversation = payload
        .get("conversation_id")
        .is_some_and(|v| v.is_string());
    let workspace = payload.get("workspace_roots").is_some_and(|v| v.is_array());
    (!version.is_empty() && !event.is_empty() && (conversation || workspace)).then_some(event)
}

/// Normalize a harness-native event name to the canonical vocabulary.
/// Returns `None` for unknown events (callers treat them as no-ops).
pub fn normalize_event(quirk: &HarnessQuirk, event: &str) -> Option<&'static str> {
    let lowered = event.trim();
    for (harness_event, canonical) in quirk.event_map {
        if harness_event.eq_ignore_ascii_case(lowered) {
            return Some(canonical);
        }
    }
    // Passthrough for already-canonical names (works for any harness).
    CANONICAL_EVENTS
        .iter()
        .find(|canonical| lowered == **canonical)
        .copied()
}

/// Canonical event vocabulary.
pub const CANONICAL_EVENTS: &[&str] = &[
    "session_start",
    "user_prompt_submit",
    "pre_tool_use",
    "post_tool_use",
    "tool_failure",
    "pre_compact",
    "post_compaction",
    "stop",
    // A turn that ended on an API error. Deliberately distinct from `stop`:
    // the finalize/seal pipeline keys on `stop`, so folding an errored turn
    // into it would seal it as a clean session boundary.
    "stop_failure",
    "session_end",
    "subagent_start",
    "subagent_stop",
    "notification",
];

/// Event kinds driving the hook command's behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    /// Resume events: print the hook digest to stdout.
    Resume,
    /// Capture events: append a sanitized observation to the spool.
    Capture,
    /// Checkpoint events: checkpoint from the spool tail (+handoff on stop/session_end).
    Checkpoint,
}

/// Classify a canonical event.
pub fn event_kind(canonical: &str) -> Option<EventKind> {
    match canonical {
        // Resume only on session_start; user_prompt_submit captures corrections.
        // kimi-code is the exception — hook.rs also calls resume on prompt-submit
        // when injection is UserPromptSubmit (SessionStart stdout is discarded).
        "session_start" => Some(EventKind::Resume),
        "user_prompt_submit" => Some(EventKind::Capture),
        "pre_tool_use" | "post_tool_use" | "notification" | "subagent_start" | "subagent_stop" => {
            Some(EventKind::Capture)
        }
        "tool_failure" | "pre_compact" | "post_compaction" | "stop" | "stop_failure"
        | "session_end" => Some(EventKind::Checkpoint),
        _ => None,
    }
}

/// Home-relative path helper (registry paths are home-relative).
pub fn quirk_path(home: &Path, rel: &str) -> PathBuf {
    home.join(rel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dot_declares_explicit_delivery_without_fabricated_hooks() {
        let dot = quirk("dot").unwrap();
        assert_eq!(dot.tier, Tier::C);
        assert!(dot.detect_cmds.is_empty());
        assert_eq!(dot.detect, &[".agents/skills/stateroot-dot"]);
        assert!(dot.hooks.is_none());
        assert!(dot.mcp.is_none());
        assert!(dot.instruction_file.is_none());
        assert_eq!(dot.events, 0);
        assert!(dot.event_map.is_empty());
        let delivery = DigestDeliveryPolicy::for_id("dot");
        assert!(!delivery.session_start_prints);
        assert!(!delivery.prompt_submit_injects);
    }

    #[test]
    fn dsh_row_shape_and_native_event_map() {
        let dsh = quirk("dsh").expect("dsh");
        assert_eq!(dsh.tier, Tier::A);
        assert_eq!(dsh.instruction_file, Some(".dsh/AGENTS.md"));
        let hooks = dsh.hooks.expect("hooks");
        assert_eq!(hooks.path, ".dsh/cordis.patch.yml");
        assert_eq!(hooks.format, HookFormat::CordisPlugin);
        let mcp = dsh.mcp.expect("mcp");
        assert_eq!(mcp.path, ".dsh/cordis.patch.yml");
        assert_eq!(mcp.shape, McpShape::CordisPatch);
        assert_eq!(dsh.injection, Injection::McpPull);
        assert!(dsh.compact_injection);
        assert_eq!(normalize_event(dsh, "tools/result"), Some("post_tool_use"));
        assert_eq!(normalize_event(dsh, "agent/turn-stopping"), Some("stop"));
        assert_eq!(
            normalize_event(dsh, "compaction/end"),
            Some("post_compaction")
        );
        assert_eq!(
            normalize_event(dsh, "session/disposed"),
            Some("session_end")
        );
        assert_eq!(normalize_event(dsh, "session_start"), Some("session_start"));
        let policy = dsh.delivery();
        assert_eq!(policy.tier, DeliveryTier::Automatic);
        assert!(policy.session_start_prints);
        assert!(policy.session_start_marks);
        assert!(policy.prompt_submit_injects);
        assert_eq!(transcript_reader_id("dsh"), Some("dsh"));
    }

    #[test]
    fn registry_has_unique_rows() {
        let mut ids: Vec<&str> = ADAPTERS.iter().map(|q| q.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), ADAPTERS.len(), "duplicate ids in registry");
        for q in ADAPTERS {
            assert!(!q.display.is_empty(), "{}: empty display", q.id);
            assert!(!q.detect.is_empty(), "{}: no detect markers", q.id);
            assert!(
                !q.detect_cmds.is_empty() || q.id == "dot" || is_desktop(q.id),
                "{}: no detect commands",
                q.id
            );
            match q.tier {
                Tier::A => assert!(q.hooks.is_some(), "{}: Tier A without hooks", q.id),
                Tier::B | Tier::C => {}
            }
            // Every event_map canonical target is a known canonical event.
            for (_, canonical) in q.event_map {
                assert!(
                    CANONICAL_EVENTS.contains(canonical),
                    "{}: unknown canonical event {canonical}",
                    q.id
                );
            }
        }
    }

    #[test]
    fn hermes_row_shape() {
        let hermes = quirk("hermes").expect("hermes row");
        assert_eq!(hermes.tier, Tier::A);
        assert_eq!(hermes.detect, &[".hermes"]);
        assert_eq!(hermes.detect_cmds, &["hermes"]);
        assert_eq!(hermes.instruction_file, Some(".hermes/SOUL.md"));
        let mcp = hermes.mcp.expect("hermes mcp target");
        assert_eq!(mcp.path, ".hermes/config.yaml");
        assert_eq!(mcp.shape, McpShape::YamlMcpServers);
        let hooks = hermes.hooks.expect("hermes hooks target");
        assert_eq!(hooks.path, ".hermes/config.yaml");
        assert!(matches!(hooks.format, HookFormat::YamlHooks));
        assert_eq!(hermes.injection, Injection::ContextJson);
        // Turn checkpoint and session teardown are distinct native events.
        assert_eq!(
            normalize_event(hermes, "on_session_end"),
            Some("stop"),
            "on_session_end fires per turn — it is the turn checkpoint"
        );
        assert_eq!(
            normalize_event(hermes, "on_session_finalize"),
            Some("session_end"),
            "on_session_finalize is the real session teardown"
        );
        assert_eq!(
            normalize_event(hermes, "pre_llm_call"),
            Some("user_prompt_submit")
        );
        // on_session_reset is unmapped: its session_id is the NEW session.
        assert!(
            !hermes
                .event_map
                .iter()
                .any(|(event, _)| *event == "on_session_reset"),
            "on_session_reset must not be installed"
        );
        let policy = hermes.delivery();
        assert_eq!(policy.tier, DeliveryTier::Automatic);
        assert_eq!(policy.primary_event, "user_prompt_submit");
        assert!(policy.session_start_prints);
        assert!(!policy.session_start_marks);
        assert!(policy.prompt_submit_injects);
        assert!(
            policy.note.contains("pre_llm_call"),
            "hermes note must name the verified injection event"
        );
    }

    #[test]
    fn commandcode_row_shape_and_event_mapping() {
        let cc = quirk("commandcode").expect("commandcode row");
        assert_eq!(cc.display, "Command Code");
        assert_eq!(cc.tier, Tier::A);
        assert_eq!(cc.detect, &[".commandcode"]);
        assert_eq!(cc.detect_cmds, &["command-code", "cmdc"]);
        assert_eq!(cc.instruction_file, Some(".commandcode/AGENTS.md"));
        let mcp = cc.mcp.expect("commandcode mcp target");
        assert_eq!(mcp.path, ".commandcode/mcp.json");
        assert_eq!(mcp.shape, McpShape::McpServersJson);
        let hooks = cc.hooks.expect("commandcode hooks target");
        assert_eq!(hooks.path, ".commandcode/settings.json");
        assert!(matches!(hooks.format, HookFormat::CommandCodeJson));
        assert_eq!(cc.injection, Injection::StdoutJson);
        // No PreCompact event exists on this harness.
        assert!(!cc.compact_injection);
        assert_eq!(
            cc.events,
            super::es::SESSION_START | super::es::POST_TOOL_USE | super::es::STOP
        );
        assert!(cc.legacy_id.is_none());
        for (harness_event, canonical) in [
            ("SessionStart", "session_start"),
            ("PreToolUse", "pre_tool_use"),
            ("PostToolUse", "post_tool_use"),
            ("Stop", "stop"),
        ] {
            assert_eq!(
                normalize_event(cc, harness_event),
                Some(canonical),
                "Command Code event {harness_event} must normalize to {canonical}"
            );
        }
        // Events Command Code does not implement are never registered as dead
        // entries; they still normalize through the canonical passthrough.
        assert_eq!(cc.event_map.len(), 4);
        let policy = cc.delivery();
        assert_eq!(policy.tier, DeliveryTier::Automatic);
        assert_eq!(policy.primary_event, "session_start");
        assert!(policy.session_start_prints);
        assert!(policy.session_start_marks);
        assert!(!policy.prompt_submit_injects);
        assert!(policy.note.contains("postToolUse"));
        assert_eq!(transcript_reader_id("commandcode"), Some("commandcode"));
        // Not a persona channel: those files define tool-less subagents.
        assert_eq!(agent_file_target("commandcode"), None);
        assert_eq!(
            crate::skill_federation::normalize_harness("command-code"),
            "commandcode"
        );
        assert_eq!(
            crate::skill_federation::normalize_harness("cmdc"),
            "commandcode"
        );
    }

    #[test]
    fn codebuddy_row_shape_and_event_mapping() {
        let cb = quirk("codebuddy").expect("codebuddy row");
        assert_eq!(cb.tier, Tier::A);
        assert!(cb.detect.contains(&".codebuddy"));
        assert!(cb.detect.iter().any(|p| p.ends_with("/buddycn.cmd")));
        assert_eq!(
            cb.detect_cmds,
            &["codebuddy", "codebuddy-code", "cbc", "buddycn", "buddy"]
        );
        assert_eq!(cb.instruction_file, Some(".codebuddy/CODEBUDDY.md"));
        let mcp = cb.mcp.expect("codebuddy mcp target");
        assert_eq!(mcp.path, ".codebuddy/.mcp.json");
        assert_eq!(mcp.shape, McpShape::McpServersJson);
        let hooks = cb.hooks.expect("codebuddy hooks target");
        assert_eq!(hooks.path, ".codebuddy/settings.json");
        assert!(matches!(hooks.format, HookFormat::NestedJson));
        assert_eq!(cb.injection, Injection::StdoutJson);
        assert!(cb.compact_injection);
        assert_eq!(cb.events, super::es::ALL);
        assert!(cb.legacy_id.is_none());
        for (harness_event, canonical) in [
            ("SessionStart", "session_start"),
            ("SessionEnd", "session_end"),
            ("UserPromptSubmit", "user_prompt_submit"),
            ("PreToolUse", "pre_tool_use"),
            ("PostToolUse", "post_tool_use"),
            ("PostToolUseFailure", "tool_failure"),
            ("PreCompact", "pre_compact"),
            ("PostCompact", "post_compaction"),
            ("Stop", "stop"),
            ("SubagentStart", "subagent_start"),
            ("SubagentStop", "subagent_stop"),
        ] {
            assert_eq!(
                normalize_event(cb, harness_event),
                Some(canonical),
                "CodeBuddy event {harness_event} must normalize to {canonical}"
            );
        }
        assert_eq!(normalize_event(cb, "NotARealEvent"), None);
        let policy = cb.delivery();
        assert_eq!(policy.tier, DeliveryTier::Automatic);
        assert_eq!(policy.primary_event, "session_start");
        assert!(policy.session_start_prints);
        assert!(policy.session_start_marks);
        assert!(policy.prompt_submit_injects);
    }

    #[test]
    fn copilot_row_shape_and_delivery() {
        let copilot = quirk("vscode-copilot").expect("copilot row");
        assert_eq!(copilot.tier, Tier::A);
        let hooks = copilot.hooks.expect("copilot hooks");
        assert_eq!(hooks.path, ".copilot/hooks/stateroot.json");
        assert!(matches!(hooks.format, HookFormat::CopilotJson));
        assert_eq!(copilot.injection, Injection::StdoutJson);
        // Never PreToolUse: Copilot command hooks are fail-closed there —
        // we must never be able to block a tool call.
        assert!(!copilot
            .event_map
            .iter()
            .any(|(event, _)| *event == "PreToolUse"));
        // Every registered event normalizes to a known canonical event.
        assert_eq!(copilot.event_map.len(), 6);
        let policy = copilot.delivery();
        assert_eq!(policy.tier, DeliveryTier::Automatic);
        assert_eq!(policy.primary_event, "session_start");
        assert!(policy.session_start_marks);
        assert!(!policy.prompt_submit_injects);
    }

    #[test]
    fn antigravity_row_shape_and_delivery() {
        let agy = quirk("antigravity").expect("antigravity row");
        assert_eq!(agy.tier, Tier::A);
        assert_eq!(agy.injection, Injection::AntigravityJson);
        let hooks = agy.hooks.expect("antigravity hooks");
        assert_eq!(hooks.path, ".gemini/config/hooks.json");
        assert!(matches!(hooks.format, HookFormat::NamedGroupsJson));
        // Native contract (antigravity.google/docs/hooks): SessionStart is the
        // real conversation boundary; PreInvocation stays mapped for legacy
        // hosts that never fire it (hook.rs dedupes mid-turn PreInvocations
        // by delivery state, not the invocation counter).
        assert_eq!(normalize_event(agy, "SessionStart"), Some("session_start"));
        assert_eq!(normalize_event(agy, "PreInvocation"), Some("session_start"));
        assert_eq!(normalize_event(agy, "PreToolUse"), Some("pre_tool_use"));
        assert_eq!(normalize_event(agy, "PostToolUse"), Some("post_tool_use"));
        assert_eq!(normalize_event(agy, "Stop"), Some("stop"));
        assert_eq!(agy.event_map.len(), 5);
        let policy = agy.delivery();
        assert_eq!(policy.tier, DeliveryTier::Automatic);
        assert_eq!(policy.primary_event, "session_start");
        assert!(policy.session_start_prints);
        assert!(policy.session_start_marks);
        assert!(!policy.prompt_submit_injects);
    }

    #[test]
    fn legacy_ids_cover_the_remaining_legacy_installers() {
        for legacy in ["claude", "codex", "cursor", "gemini", "kimi-code", "kimi"] {
            assert!(
                quirk_by_legacy_id(legacy).is_some(),
                "missing legacy id {legacy}"
            );
        }
    }

    #[test]
    fn event_normalization() {
        let claude = quirk("claude-code").expect("claude");
        assert_eq!(
            normalize_event(claude, "SessionStart"),
            Some("session_start")
        );
        assert_eq!(
            normalize_event(claude, "UserPromptSubmit"),
            Some("user_prompt_submit")
        );
        // Claude Code's native failure and post-compaction events map onto
        // canonicals that already existed for Kimi Code and CodeBuddy.
        assert_eq!(
            normalize_event(claude, "PostToolUseFailure"),
            Some("tool_failure")
        );
        assert_eq!(
            normalize_event(claude, "PostCompact"),
            Some("post_compaction")
        );
        // An errored turn keeps its own canonical: folding it into `stop`
        // would seal it through the finalize pipeline.
        assert_eq!(normalize_event(claude, "StopFailure"), Some("stop_failure"));
        assert_eq!(event_kind("stop_failure"), Some(EventKind::Checkpoint));
        assert_eq!(normalize_event(claude, "Stop"), Some("stop"));
        let cursor = quirk("cursor").expect("cursor");
        assert_eq!(
            normalize_event(cursor, "beforeSubmitPrompt"),
            Some("user_prompt_submit")
        );
        assert_eq!(
            normalize_event(cursor, "postToolUseFailure"),
            Some("tool_failure")
        );
        let gemini = quirk("gemini-cli").expect("gemini");
        assert_eq!(normalize_event(gemini, "PreCompress"), Some("pre_compact"));
        let pi = quirk("pi").expect("pi");
        assert_eq!(
            normalize_event(pi, "before_agent_start"),
            Some("user_prompt_submit")
        );
        assert_eq!(normalize_event(pi, "tool_call"), Some("pre_tool_use"));
        assert_eq!(normalize_event(pi, "agent_end"), Some("stop"));
        // Passthrough canonical names work everywhere.
        assert_eq!(normalize_event(gemini, "stop"), Some("stop"));
        assert_eq!(normalize_event(claude, "NotARealEvent"), None);
    }

    #[test]
    fn event_kinds() {
        assert_eq!(event_kind("session_start"), Some(EventKind::Resume));
        assert_eq!(event_kind("user_prompt_submit"), Some(EventKind::Capture));
        assert_eq!(event_kind("post_tool_use"), Some(EventKind::Capture));
        assert_eq!(event_kind("tool_failure"), Some(EventKind::Checkpoint));
        assert_eq!(event_kind("stop_failure"), Some(EventKind::Checkpoint));
        assert_eq!(event_kind("post_compaction"), Some(EventKind::Checkpoint));
        assert_eq!(event_kind("stop"), Some(EventKind::Checkpoint));
        assert_eq!(event_kind("nonsense"), None);
    }

    #[test]
    fn vscode_copilot_uses_servers_key() {
        let copilot = quirk("vscode-copilot").expect("copilot");
        let mcp = copilot.mcp.expect("mcp target");
        assert_eq!(mcp.shape, McpShape::ServersJson);
    }

    #[test]
    fn every_adapter_declares_a_truthful_delivery_policy() {
        for quirk in ADAPTERS {
            let policy = quirk.delivery();
            assert_eq!(
                policy,
                DigestDeliveryPolicy::for_id(quirk.id),
                "{}: delivery() must be explicit",
                quirk.id
            );
            match quirk.id {
                "kimi-code" | "kimi-work" => {
                    assert_eq!(policy.primary_event, "user_prompt_submit");
                    assert!(!policy.session_start_prints);
                    assert!(policy.prompt_submit_injects);
                    assert_eq!(policy.tier, DeliveryTier::Automatic);
                }
                "cursor" => {
                    // Cursor starts on sessionStart and restores an armed
                    // compaction re-anchor through postToolUse.
                    assert!(policy.session_start_prints);
                    assert!(policy.session_start_marks);
                    assert!(!policy.prompt_submit_injects);
                    assert!(policy.note.contains("postToolUse"));
                    assert_eq!(policy.tier, DeliveryTier::Automatic);
                }
                "openclaw" | "opencode" | "omp" => {
                    assert!(policy.prompt_submit_injects);
                    assert!(!policy.session_start_marks);
                    assert_eq!(policy.tier, DeliveryTier::Automatic);
                }
                "pi" => {
                    assert_eq!(policy.primary_event, "user_prompt_submit");
                    assert!(policy.session_start_prints);
                    assert!(!policy.session_start_marks);
                    assert!(policy.prompt_submit_injects);
                    assert_eq!(policy.tier, DeliveryTier::Automatic);
                    assert!(
                        policy.note.contains("before_agent_start"),
                        "pi note must name the verified injection event"
                    );
                }
                "dot" | "crush" | "zero" => {
                    assert_eq!(policy.tier, DeliveryTier::Degraded);
                    assert!(!policy.prompt_submit_injects);
                }
                "hermes" => {
                    assert_eq!(policy.primary_event, "user_prompt_submit");
                    assert!(policy.session_start_prints);
                    assert!(!policy.session_start_marks);
                    assert!(policy.prompt_submit_injects);
                    assert_eq!(policy.tier, DeliveryTier::Automatic);
                }
                "vscode-copilot" => {
                    assert_eq!(policy.primary_event, "session_start");
                    assert!(policy.session_start_prints);
                    assert!(policy.session_start_marks);
                    assert!(!policy.prompt_submit_injects);
                    assert_eq!(policy.tier, DeliveryTier::Automatic);
                    assert!(
                        policy.note.contains("additionalContext"),
                        "copilot note must name the verified injection channel"
                    );
                }
                "dsh" => {
                    assert_eq!(policy.primary_event, "session_start");
                    assert!(policy.session_start_prints);
                    assert!(policy.session_start_marks);
                    assert!(policy.prompt_submit_injects);
                    assert_eq!(policy.tier, DeliveryTier::Automatic);
                    assert!(
                        policy.note.contains("agent/pre-step"),
                        "dsh note must name the verified injection channel"
                    );
                }
                "claude-code" | "codex" | "kimi" | "codebuddy" | "devin" | "chatgpt-work"
                | "workbuddy" | "claude-cowork" => {
                    assert!(policy.session_start_marks);
                    assert!(policy.prompt_submit_injects);
                    assert_eq!(policy.tier, DeliveryTier::Automatic);
                }
                "commandcode" => {
                    // No UserPromptSubmit/PreCompact event exists here.
                    assert_eq!(policy.primary_event, "session_start");
                    assert!(policy.session_start_prints);
                    assert!(policy.session_start_marks);
                    assert!(!policy.prompt_submit_injects);
                    assert_eq!(policy.tier, DeliveryTier::Automatic);
                    assert!(
                        policy.note.contains("postToolUse"),
                        "commandcode note must name the compaction recovery channel"
                    );
                }
                "gemini-cli" | "antigravity" => {
                    assert!(policy.session_start_marks);
                    assert!(!policy.prompt_submit_injects);
                    assert_eq!(policy.tier, DeliveryTier::Automatic);
                    if quirk.id == "antigravity" {
                        assert!(
                            policy.note.contains("injectSteps"),
                            "antigravity note must name the verified injection envelope"
                        );
                    }
                }
                "grok" => {
                    assert!(!policy.session_start_marks);
                    assert!(policy.prompt_submit_injects);
                }
                other => panic!("add a delivery assertion for {other}"),
            }
        }
    }
}
