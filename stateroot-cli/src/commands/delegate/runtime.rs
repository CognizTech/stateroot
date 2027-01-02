use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Result};
use serde_json::{json, Value};
use stateroot_core::skill_federation::HarnessEntry;

use crate::cli::DelegateArgs;

pub(crate) const RUNTIME_SCHEMA: &str = "stateroot.delegation-runtime.v1";
pub(crate) const COORDINATION_SCHEMA: &str = "stateroot.delegation-coordination.v1";
const INSPECTION_SCHEMA: &str = "stateroot.delegation-runtime-inspection.v1";
const AUDIT_SCHEMA: &str = "stateroot.delegation-runtime-audit.v1";

const CLAUDE_EFFORT: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const CODEBUDDY_EFFORT: &[&str] = &["minimal", "low", "medium", "high", "xhigh", "max"];
const PI_THINKING: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];
const OPENCLAW_THINKING: &[&str] = &[
    "off", "minimal", "low", "medium", "high", "xhigh", "adaptive", "max", "ultra",
];
const PI_PROVIDER_ENVS: &[(&str, &str)] = &[
    ("anthropic", "ANTHROPIC_API_KEY"),
    ("ant-ling", "ANT_LING_API_KEY"),
    ("azure-openai-responses", "AZURE_OPENAI_API_KEY"),
    ("openai", "OPENAI_API_KEY"),
    ("deepseek", "DEEPSEEK_API_KEY"),
    ("nvidia", "NVIDIA_API_KEY"),
    ("google", "GEMINI_API_KEY"),
    ("google-gemini", "GEMINI_API_KEY"),
    ("amazon-bedrock", "AWS_BEARER_TOKEN_BEDROCK"),
    ("mistral", "MISTRAL_API_KEY"),
    ("groq", "GROQ_API_KEY"),
    ("cerebras", "CEREBRAS_API_KEY"),
    ("cloudflare-ai-gateway", "CLOUDFLARE_API_KEY"),
    ("cloudflare-workers-ai", "CLOUDFLARE_API_KEY"),
    ("xai", "XAI_API_KEY"),
    ("openrouter", "OPENROUTER_API_KEY"),
    ("vercel-ai-gateway", "AI_GATEWAY_API_KEY"),
    ("zai", "ZAI_API_KEY"),
    ("zai-coding-cn", "ZAI_CODING_CN_API_KEY"),
    ("opencode", "OPENCODE_API_KEY"),
    ("opencode-go", "OPENCODE_API_KEY"),
    ("radius", "RADIUS_API_KEY"),
    ("huggingface", "HF_TOKEN"),
    ("fireworks", "FIREWORKS_API_KEY"),
    ("together", "TOGETHER_API_KEY"),
    ("baseten", "BASETEN_API_KEY"),
    ("kimi", "KIMI_API_KEY"),
    ("kimi-coding", "KIMI_API_KEY"),
    ("minimax", "MINIMAX_API_KEY"),
    ("minimax-cn", "MINIMAX_CN_API_KEY"),
    ("qwen-token-plan", "QWEN_TOKEN_PLAN_API_KEY"),
    ("qwen-token-plan-individual", "QWEN_TOKEN_PLAN_API_KEY"),
    ("qwen-token-plan-cn", "QWEN_TOKEN_PLAN_CN_API_KEY"),
    ("xiaomi", "XIAOMI_API_KEY"),
    ("xiaomi-token-plan-cn", "XIAOMI_TOKEN_PLAN_CN_API_KEY"),
    ("xiaomi-token-plan-ams", "XIAOMI_TOKEN_PLAN_AMS_API_KEY"),
    ("xiaomi-token-plan-sgp", "XIAOMI_TOKEN_PLAN_SGP_API_KEY"),
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RuntimeRequest {
    pub model: Option<String>,
    pub provider: Option<String>,
    pub reasoning: Option<String>,
}

impl RuntimeRequest {
    pub(crate) fn from_args(args: &DelegateArgs) -> Result<Self> {
        Self::new(
            args.model.as_deref(),
            args.provider.as_deref(),
            args.reasoning.as_deref(),
        )
    }

    pub(crate) fn new(
        model: Option<&str>,
        provider: Option<&str>,
        reasoning: Option<&str>,
    ) -> Result<Self> {
        Ok(Self {
            model: model
                .map(|value| validated_value("model", value))
                .transpose()?,
            provider: provider
                .map(|value| validated_value("provider", value))
                .transpose()?,
            reasoning: reasoning
                .map(|value| validated_value("reasoning", value))
                .transpose()?,
        })
    }

    pub(crate) fn is_default(&self) -> bool {
        self.model.is_none() && self.provider.is_none() && self.reasoning.is_none()
    }

    pub(crate) fn has_any(&self) -> bool {
        !self.is_default()
    }

    pub(crate) fn json(&self) -> Value {
        json!({
            "model": self.model,
            "provider": self.provider,
            "reasoning": self.reasoning,
        })
    }

    pub(crate) fn with_defaults_from(&self, prior: Option<&RuntimeRequest>) -> Self {
        let Some(prior) = prior else {
            return self.clone();
        };
        Self {
            model: self.model.clone().or_else(|| prior.model.clone()),
            provider: self.provider.clone().or_else(|| prior.provider.clone()),
            reasoning: self.reasoning.clone().or_else(|| prior.reasoning.clone()),
        }
    }

    pub(crate) fn push_cli_flags(&self, out: &mut Vec<String>) {
        if let Some(value) = &self.model {
            out.push("--model".into());
            out.push(value.clone());
        }
        if let Some(value) = &self.provider {
            out.push("--provider".into());
            out.push(value.clone());
        }
        if let Some(value) = &self.reasoning {
            out.push("--reasoning".into());
            out.push(value.clone());
        }
    }

    fn entries(&self) -> [(&'static str, Option<&str>); 3] {
        [
            ("model", self.model.as_deref()),
            ("provider", self.provider.as_deref()),
            ("reasoning", self.reasoning.as_deref()),
        ]
    }
}

fn validated_value(option: &str, raw: &str) -> Result<String> {
    ensure!(
        !raw.is_empty(),
        "invalid --{option} value: empty value is not allowed"
    );
    ensure!(
        raw.len() <= 128,
        "invalid --{option} value: exceeds 128 bytes"
    );
    ensure!(
        !raw.starts_with('-'),
        "invalid --{option} value: must not start with '-'"
    );
    let allowed = |ch: char| match option {
        "model" | "provider" => {
            ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | ':' | '/' | '@' | '+' | '-')
        }
        _ => ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'),
    };
    ensure!(
        raw.chars().all(allowed),
        "invalid --{option} value: only safe ASCII identifier characters are allowed"
    );
    Ok(raw.to_string())
}

pub(crate) fn request_fingerprint(
    harness: &str,
    task: &str,
    worktree: Option<&str>,
    request: &RuntimeRequest,
) -> Value {
    let mut fingerprint = json!({
        "harness": harness,
        "task": task,
        "worktree": worktree,
    });
    if !request.is_default() {
        fingerprint["runtime"] = request.json();
    }
    fingerprint
}

pub(crate) fn recorded_request(record: &Value) -> Option<RuntimeRequest> {
    let runtime = record.get("runtime")?;
    if runtime.get("schema_version").and_then(Value::as_str) != Some(RUNTIME_SCHEMA) {
        return None;
    }
    let requested = runtime.get("requested")?;
    let value = |key: &str| requested.get(key).and_then(Value::as_str);
    RuntimeRequest::new(value("model"), value("provider"), value("reasoning")).ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuditStatus {
    Verified,
    Unknown,
}

impl AuditStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Support {
    Supported,
    Unavailable,
    Unknown,
}

impl Support {
    fn as_str(self) -> &'static str {
        match self {
            Self::Supported => "supported",
            Self::Unavailable => "unavailable",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mapping {
    None,
    Flag(&'static str),
    CodexProvider,
    CodexReasoning,
}

impl Mapping {
    fn label(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Flag(flag) => Some(flag),
            Self::CodexProvider => Some("-c model_provider / --oss --local-provider"),
            Self::CodexReasoning => Some("-c model_reasoning_effort"),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct OptionAudit {
    support: Support,
    mapping: Mapping,
    allowed: Option<&'static [&'static str]>,
    detail: &'static str,
}

const UNKNOWN_OPTION_DETAIL: &str =
    "no current adapter audit on this host; supported option flags are not asserted";
const UNKNOWN_OPTION: OptionAudit = OptionAudit {
    support: Support::Unknown,
    mapping: Mapping::None,
    allowed: None,
    detail: UNKNOWN_OPTION_DETAIL,
};

#[derive(Debug, Clone, Copy)]
struct AdapterAudit {
    harness: &'static str,
    evidence_id: &'static str,
    version: Option<&'static str>,
    evidence: &'static str,
    model: OptionAudit,
    provider: OptionAudit,
    reasoning: OptionAudit,
}

const AUDITS: &[AdapterAudit] = &[
    AdapterAudit {
        harness: "claude",
        evidence_id: "claude/2.1.337",
        version: Some("2.1.337"),
        evidence: "claude --help observed 2026-12-30",
        model: OptionAudit {
            support: Support::Supported,
            mapping: Mapping::Flag("--model"),
            allowed: None,
            detail: "current help exposes --model <model>",
        },
        provider: OptionAudit {
            support: Support::Unavailable,
            mapping: Mapping::None,
            allowed: None,
            detail: "current help exposes no provider flag; provider selection stays in profile settings/environment (STATEROOT_CLAUDE_SETTINGS or native settings)",
        },
        reasoning: OptionAudit {
            support: Support::Supported,
            mapping: Mapping::Flag("--effort"),
            allowed: Some(CLAUDE_EFFORT),
            detail: "current help exposes --effort (low, medium, high, xhigh, max)",
        },
    },
    AdapterAudit {
        harness: "codex",
        evidence_id: "codex/0.173.0",
        version: Some("0.173.0"),
        evidence: "codex exec --help and installed 0.173.0 binary config keys observed 2026-12-30",
        model: OptionAudit {
            support: Support::Supported,
            mapping: Mapping::Flag("--model"),
            allowed: None,
            detail: "codex exec help exposes -m, --model <MODEL>",
        },
        provider: OptionAudit {
            support: Support::Supported,
            mapping: Mapping::CodexProvider,
            allowed: None,
            detail: "lmstudio/ollama use --oss --local-provider; other provider ids use -c model_provider=\"...\"",
        },
        reasoning: OptionAudit {
            support: Support::Supported,
            mapping: Mapping::CodexReasoning,
            allowed: None,
            detail: "installed 0.173.0 binary exposes model_reasoning_effort config override; accepted level is validated by the target",
        },
    },
    AdapterAudit {
        harness: "kimi",
        evidence_id: "kimi/2.10.0",
        version: Some("2.10.0"),
        evidence: "kimi --help observed 2026-12-30",
        model: OptionAudit {
            support: Support::Supported,
            mapping: Mapping::Flag("--model"),
            allowed: None,
            detail: "current help exposes -m, --model <model>",
        },
        provider: OptionAudit {
            support: Support::Unavailable,
            mapping: Mapping::None,
            allowed: None,
            detail: "current help exposes no per-run provider flag; kimi provider manages configured providers",
        },
        reasoning: OptionAudit {
            support: Support::Unavailable,
            mapping: Mapping::None,
            allowed: None,
            detail: "current help exposes no reasoning/effort flag",
        },
    },
    AdapterAudit {
        harness: "commandcode",
        evidence_id: "commandcode/1.100.3",
        version: Some("1.100.3"),
        evidence: "command-code --help observed 2026-12-30",
        model: OptionAudit {
            support: Support::Supported,
            mapping: Mapping::Flag("--model"),
            allowed: None,
            detail: "current help exposes -m, --model <model>",
        },
        provider: OptionAudit {
            support: Support::Unavailable,
            mapping: Mapping::None,
            allowed: None,
            detail: "current help exposes no per-run provider flag; account and BYOK provider configuration is harness-managed",
        },
        reasoning: OptionAudit {
            support: Support::Supported,
            mapping: Mapping::Flag("--effort"),
            allowed: None,
            detail: "current help exposes --effort with model-dependent levels; accepted level is validated by the target",
        },
    },
    AdapterAudit {
        harness: "codebuddy",
        evidence_id: "codebuddy/2.191.1",
        version: Some("2.191.1"),
        evidence: "codebuddy --help observed 2026-12-30",
        model: OptionAudit {
            support: Support::Supported,
            mapping: Mapping::Flag("--model"),
            allowed: None,
            detail: "current help exposes --model <model> with an enumerated supported model list",
        },
        provider: OptionAudit {
            support: Support::Unavailable,
            mapping: Mapping::None,
            allowed: None,
            detail: "current help exposes no provider flag",
        },
        reasoning: OptionAudit {
            support: Support::Supported,
            mapping: Mapping::Flag("--effort"),
            allowed: Some(CODEBUDDY_EFFORT),
            detail: "current help exposes --effort (minimal, low, medium, high, xhigh, max)",
        },
    },
    AdapterAudit {
        harness: "openclaw",
        evidence_id: "openclaw/2026.11.7",
        version: Some("2026.11.7"),
        evidence: "openclaw agent --help observed 2026-12-30",
        model: OptionAudit {
            support: Support::Supported,
            mapping: Mapping::Flag("--model"),
            allowed: None,
            detail: "agent help exposes --model <id> (provider/model or model id)",
        },
        provider: OptionAudit {
            support: Support::Unavailable,
            mapping: Mapping::None,
            allowed: None,
            detail: "agent help exposes no separate provider flag; use --model provider/model or a model id",
        },
        reasoning: OptionAudit {
            support: Support::Supported,
            mapping: Mapping::Flag("--thinking"),
            allowed: Some(OPENCLAW_THINKING),
            detail: "agent help exposes --thinking (off, minimal, low, medium, high, xhigh, adaptive, max, ultra)",
        },
    },
    AdapterAudit {
        harness: "pi",
        evidence_id: "pi/0.84.2",
        version: Some("0.84.2"),
        evidence: "pi 0.84.2 installed docs/usage.md Model Options and providers.md observed 2026-12-30",
        model: OptionAudit {
            support: Support::Supported,
            mapping: Mapping::Flag("--model"),
            allowed: None,
            detail: "installed docs expose --model <pattern> (provider/id and optional :thinking)",
        },
        provider: OptionAudit {
            support: Support::Supported,
            mapping: Mapping::Flag("--provider"),
            allowed: None,
            detail: "installed docs expose --provider <name>",
        },
        reasoning: OptionAudit {
            support: Support::Supported,
            mapping: Mapping::Flag("--thinking"),
            allowed: Some(PI_THINKING),
            detail: "installed docs expose --thinking (off, minimal, low, medium, high, xhigh, max)",
        },
    },
    AdapterAudit {
        harness: "dsh",
        evidence_id: "dsh/headless-help-2026-12-30",
        version: None,
        evidence: "dsh --profile headless --help observed 2026-12-30; profile version was not captured",
        model: OptionAudit {
            support: Support::Unavailable,
            mapping: Mapping::None,
            allowed: None,
            detail: "current headless profile help exposes no model flag; model selection stays in profile configuration",
        },
        provider: OptionAudit {
            support: Support::Unavailable,
            mapping: Mapping::None,
            allowed: None,
            detail: "current headless profile help exposes no provider flag; provider and credential stay in profile configuration",
        },
        reasoning: OptionAudit {
            support: Support::Unavailable,
            mapping: Mapping::None,
            allowed: None,
            detail: "current headless profile help exposes no reasoning flag",
        },
    },
];

impl AdapterAudit {
    fn option(&self, option: &str) -> &OptionAudit {
        match option {
            "model" => &self.model,
            "provider" => &self.provider,
            _ => &self.reasoning,
        }
    }
}

fn audit_for(harness: &str) -> Option<&'static AdapterAudit> {
    AUDITS.iter().find(|audit| audit.harness == harness)
}

fn current_evidence_id(harness: &str) -> String {
    audit_for(harness)
        .map(|audit| audit.evidence_id.to_string())
        .unwrap_or_else(|| format!("{harness}/unknown"))
}

fn option_json(option: &OptionAudit) -> Value {
    json!({"status":option.support.as_str(),"flag":option.mapping.label(),"allowed_values":option.allowed,"detail":option.detail})
}

fn options_json(audit: Option<&AdapterAudit>) -> Value {
    match audit {
        Some(audit) => json!({
            "model": option_json(&audit.model),
            "provider": option_json(&audit.provider),
            "reasoning": option_json(&audit.reasoning),
        }),
        None => json!({
            "model": option_json(&UNKNOWN_OPTION),
            "provider": option_json(&UNKNOWN_OPTION),
            "reasoning": option_json(&UNKNOWN_OPTION),
        }),
    }
}

fn adapter_record_json(harness: &str, audit: Option<&AdapterAudit>) -> Value {
    json!({
        "harness": harness,
        "audit_status": audit
            .map(|_| AuditStatus::Verified.as_str())
            .unwrap_or(AuditStatus::Unknown.as_str()),
        "evidence_id": current_evidence_id(harness),
        "version": audit.and_then(|audit| audit.version),
        "evidence": audit
            .map(|audit| audit.evidence)
            .unwrap_or("no current adapter audit for this harness on this host"),
        "options": options_json(audit),
    })
}

struct AppliedOption {
    option: &'static str,
    value: String,
    argv: Vec<String>,
}

fn mapping_args(mapping: Mapping, value: &str) -> Option<Vec<String>> {
    match mapping {
        Mapping::Flag(flag) => Some(vec![flag.to_string(), value.to_string()]),
        Mapping::CodexProvider => {
            if matches!(value, "lmstudio" | "ollama") {
                Some(vec![
                    "--oss".into(),
                    "--local-provider".into(),
                    value.into(),
                ])
            } else {
                Some(vec!["-c".into(), format!("model_provider=\"{value}\"")])
            }
        }
        Mapping::CodexReasoning => Some(vec![
            "-c".into(),
            format!("model_reasoning_effort=\"{value}\""),
        ]),
        Mapping::None => None,
    }
}

fn evaluate_request(harness: &str, request: &RuntimeRequest) -> Result<Vec<AppliedOption>> {
    let audit = audit_for(harness);
    let mut applied = Vec::new();
    for (option, value) in request.entries() {
        let Some(value) = value else {
            continue;
        };
        let Some(audit) = audit else {
            bail!(
                "runtime capability for harness '{harness}' is unknown for --{option}: no current adapter audit; refusing to invent a flag"
            );
        };
        let capability = audit.option(option);
        match capability.support {
            Support::Unknown => bail!(
                "runtime capability for harness '{harness}' is unknown for --{option}: {}",
                capability.detail
            ),
            Support::Unavailable => bail!(
                "runtime option --{option} is unavailable for harness '{harness}': {}",
                capability.detail
            ),
            Support::Supported => {}
        }
        if let Some(allowed) = capability.allowed {
            if !allowed.contains(&value) {
                bail!(
                    "{option} mismatch for harness '{harness}': requested {option} '{value}' is not in the audited values ({})",
                    allowed.join(", ")
                );
            }
        }
        // Availability depends on the provider and account at invocation.
        // A list from the developer's machine must never gate a user's model.
        let argv = mapping_args(capability.mapping, value).ok_or_else(|| {
            anyhow::anyhow!(
                "internal: supported option --{option} for harness '{harness}' has no argv mapping"
            )
        })?;
        applied.push(AppliedOption {
            option,
            value: value.to_string(),
            argv,
        });
    }
    Ok(applied)
}

pub(crate) fn validate_capabilities(harness: &str, request: &RuntimeRequest) -> Result<()> {
    evaluate_request(harness, request)?;
    Ok(())
}

fn env_source(name: &str) -> Value {
    json!({
        "kind": "environment",
        "name": name,
        "present": std::env::var_os(name).is_some(),
    })
}

fn file_source(path: Option<&Path>) -> Value {
    match path {
        Some(path) => json!({
            "kind": "file",
            "path": path.to_string_lossy(),
            "present": path.is_file(),
        }),
        None => json!({
            "kind": "file",
            "path": null,
            "present": null,
        }),
    }
}

fn credential_json(status: &str, reason: &str, sources: Vec<Value>) -> Value {
    json!({
        "status": status,
        "reason": reason,
        "evidence": "presence checks only; credential values are never read or retained",
        "retained": false,
        "sources": sources,
    })
}

fn pi_provider_env(provider: &str) -> Option<&'static str> {
    let lowered = provider.trim().to_ascii_lowercase();
    PI_PROVIDER_ENVS
        .iter()
        .find(|(name, _)| *name == lowered)
        .map(|(_, env)| *env)
}

fn credential_observation(harness: &str, provider: Option<&str>, home: Option<&Path>) -> Value {
    match harness {
        "claude" => {
            let sources = vec![
                env_source("ANTHROPIC_API_KEY"),
                env_source("ANTHROPIC_AUTH_TOKEN"),
            ];
            if sources.iter().any(|source| source["present"] == true) {
                credential_json(
                    "verified",
                    "mapped environment credential is present (presence only; value not read)",
                    sources,
                )
            } else {
                credential_json(
                    "unknown",
                    "no mapped environment credential is present; OAuth, keychain or profile settings may hold credentials and were not inspected",
                    sources,
                )
            }
        }
        "codex" => {
            let codex_home = std::env::var_os("CODEX_HOME")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .or_else(|| home.map(|home| home.join(".codex")));
            let auth_file = codex_home.map(|dir| dir.join("auth.json"));
            let sources = vec![
                env_source("OPENAI_API_KEY"),
                file_source(auth_file.as_deref()),
            ];
            if sources.iter().any(|source| source["present"] == true) {
                return credential_json(
                    "verified",
                    "known credential source is present (presence only; value and validity not read)",
                    sources,
                );
            }
            if sources.iter().any(|source| source["present"].is_null()) {
                credential_json(
                    "unknown",
                    "OPENAI_API_KEY is absent and auth.json availability could not be checked",
                    sources,
                )
            } else {
                credential_json(
                    "unavailable",
                    "OPENAI_API_KEY is absent and the codex auth.json file is absent (presence checks only)",
                    sources,
                )
            }
        }
        "pi" => {
            let auth_file = home.map(|home| home.join(".pi/agent/auth.json"));
            let auth = file_source(auth_file.as_deref());
            if auth["present"] == true {
                return credential_json(
                    "verified",
                    "pi auth.json file is present (presence only; contents not read)",
                    vec![auth],
                );
            }
            if let Some(provider) = provider {
                if let Some(env_name) = pi_provider_env(provider) {
                    let env = env_source(env_name);
                    let sources = vec![auth, env];
                    if sources.iter().any(|source| source["present"] == true) {
                        return credential_json(
                            "verified",
                            "mapped provider credential source is present (presence only)",
                            sources,
                        );
                    }
                    if sources.iter().any(|source| source["present"].is_null()) {
                        return credential_json(
                            "unknown",
                            "mapped provider environment is absent and auth.json availability could not be checked",
                            sources,
                        );
                    }
                    return credential_json(
                        "unavailable",
                        &format!(
                            "auth.json is absent and mapped provider environment {env_name} is absent (presence checks only)"
                        ),
                        sources,
                    );
                }
                return credential_json(
                    "unknown",
                    &format!(
                        "provider '{provider}' has no mapped credential source; auth file was checked for presence only"
                    ),
                    vec![auth],
                );
            }
            let any_documented = PI_PROVIDER_ENVS
                .iter()
                .any(|(_, env_name)| std::env::var_os(env_name).is_some());
            let sources = vec![
                auth,
                json!({
                    "kind": "documented_environment_group",
                    "checked": PI_PROVIDER_ENVS.len(),
                    "present": any_documented,
                }),
            ];
            if any_documented {
                credential_json(
                    "verified",
                    "a documented provider environment credential is present (presence only)",
                    sources,
                )
            } else {
                credential_json(
                    "unknown",
                    "no documented pi credential environment is present and auth.json is absent or unchecked; provider-specific auth is not fully determined",
                    sources,
                )
            }
        }
        "dsh" => {
            let sources = vec![env_source("DEEPSEEK_API_KEY")];
            if sources[0]["present"] == true {
                credential_json(
                    "verified",
                    "DEEPSEEK_API_KEY is present in the delegated environment (presence only; value not read)",
                    sources,
                )
            } else {
                credential_json(
                    "unknown",
                    "DEEPSEEK_API_KEY is absent; headless profile credential store or provider configuration was not inspected",
                    sources,
                )
            }
        }
        _ => credential_json(
            "unknown",
            &format!(
                "credential source for harness '{harness}' is not audited; no credential file or value was inspected"
            ),
            Vec::new(),
        ),
    }
}

pub(crate) struct SkillPrerequisite {
    pub slug: String,
    pub path: PathBuf,
}

pub(crate) struct PreparedRuntime {
    pub argv_args: Vec<String>,
    pub record: Value,
}

pub(crate) fn prepare(
    harness: &str,
    command: &str,
    request: &RuntimeRequest,
    skills: &[SkillPrerequisite],
    home: Option<&Path>,
) -> Result<PreparedRuntime> {
    let applied = evaluate_request(harness, request)?;
    let argv_args = applied
        .iter()
        .flat_map(|applied| applied.argv.iter().cloned())
        .collect::<Vec<_>>();
    let audit = audit_for(harness);
    let credentials = credential_observation(harness, request.provider.as_deref(), home);
    let applied_json = applied
        .iter()
        .map(|applied| {
            json!({
                "option": applied.option,
                "value": applied.value,
                "argv": applied.argv,
                "confirmation": "unknown",
            })
        })
        .collect::<Vec<_>>();
    let skills_json = skills
        .iter()
        .map(|skill| {
            json!({
                "slug": skill.slug,
                "status": "verified",
                "path": skill.path.to_string_lossy(),
            })
        })
        .collect::<Vec<_>>();
    let mut unknowns = Vec::new();
    if request.has_any() {
        unknowns.push(
            "effective model/provider/reasoning is not confirmed by the target; observed applied values cover StateRoot launch argv only"
                .to_string(),
        );
    } else {
        unknowns.push(
            "no runtime options requested; default argv preserved; effective target runtime was not observed"
                .to_string(),
        );
    }
    if audit.is_none() {
        unknowns.push(format!(
            "adapter runtime audit is unknown for harness '{harness}'; supported option flags were not asserted"
        ));
    }
    if credentials["status"] != "verified" {
        unknowns.push(format!(
            "credential prerequisite {}: {}",
            credentials["status"].as_str().unwrap_or("unknown"),
            credentials["reason"].as_str().unwrap_or("not verified")
        ));
    }
    let record = json!({
        "schema_version": RUNTIME_SCHEMA,
        "requested": request.json(),
        "observed": {
            "scope": "StateRoot launch argv only; target effective runtime unconfirmed",
            "applied": applied_json,
            "effective": {"model": "unknown", "provider": "unknown", "reasoning": "unknown"},
        },
        "adapter": adapter_record_json(harness, audit),
        "prerequisites": {
            "executable": {"status": "verified", "command": command},
            "skills": skills_json,
            "credentials": credentials,
        },
        "unknowns": unknowns,
    });
    Ok(PreparedRuntime { argv_args, record })
}

pub(crate) fn audit_report(entry: &HarnessEntry, home: Option<&Path>) -> Value {
    let harness = entry.id.as_str();
    let audit = audit_for(harness);
    let credentials = credential_observation(harness, None, home);
    let skills_supported = entry.capabilities.iter().any(|cap| cap == "skills");
    let delegation_supported = entry.capabilities.iter().any(|cap| cap == "delegation");
    let mut unknowns = Vec::new();
    if audit.is_none() {
        unknowns.push(format!(
            "adapter runtime audit is unknown for harness '{harness}'; supported option flags were not asserted"
        ));
    }
    if credentials["status"] != "verified" {
        unknowns.push(format!(
            "credential prerequisite {}: {}",
            credentials["status"].as_str().unwrap_or("unknown"),
            credentials["reason"].as_str().unwrap_or("not verified")
        ));
    }
    json!({
        "schema_version": AUDIT_SCHEMA,
        "harness": harness,
        "status": audit
            .map(|_| AuditStatus::Verified.as_str())
            .unwrap_or(AuditStatus::Unknown.as_str()),
        "evidence_id": current_evidence_id(harness),
        "version": audit.and_then(|audit| audit.version),
        "evidence": audit
            .map(|audit| audit.evidence)
            .unwrap_or("no current adapter audit for this harness on this host"),
        "options": options_json(audit),
        "required_skills": {
            "status": if skills_supported { "verified" } else { "unavailable" },
            "supported": skills_supported,
            "request": "--skill <slug>",
            "isolation": {
                "isolated_by_default": entry.delegation.skill_isolation.isolated_by_default,
                "disable_discovery_arg": entry.delegation.skill_isolation.disable_discovery_arg,
                "explicit_skill_arg": entry.delegation.skill_isolation.explicit_skill_arg,
            },
            "detail": "required StateRoot skills resolve from project and user stores; only harnesses declaring skill_isolation add native disable/explicit flags",
        },
        "required_tools": {
            "status": if delegation_supported { "verified" } else { "unknown" },
            "registry_capabilities": entry.capabilities,
            "mcp": entry.capabilities.iter().any(|cap| cap == "mcp"),
            "hooks": entry.capabilities.iter().any(|cap| cap == "hooks"),
            "detail": "native tool and MCP policy stays harness-controlled; runtime selection never disables StateRoot skill or MCP availability",
        },
        "credentials": credentials,
        "unknowns": unknowns,
    })
}

pub(crate) fn inspect_record(record: &Value) -> Value {
    let Some(runtime) = record.get("runtime").filter(|value| value.is_object()) else {
        return json!({
            "schema_version": INSPECTION_SCHEMA,
            "status": "unknown",
            "reason": "no runtime evidence recorded (older record or omitted)",
            "evidence_current": false,
            "requested": null,
            "observed": null,
            "mismatches": [],
            "effective": "unknown",
            "unknowns": ["runtime selection and effective target runtime are unknown"],
        });
    };
    let schema = runtime
        .get("schema_version")
        .and_then(Value::as_str)
        .unwrap_or("");
    let requested = runtime.get("requested").cloned().unwrap_or(Value::Null);
    let observed = runtime.get("observed").cloned().unwrap_or(Value::Null);
    if schema != RUNTIME_SCHEMA {
        return json!({
            "schema_version": INSPECTION_SCHEMA,
            "status": "unknown",
            "reason": format!(
                "runtime evidence schema '{schema}' is not current (expected '{RUNTIME_SCHEMA}'); prior evidence is not trusted"
            ),
            "evidence_current": false,
            "requested": requested,
            "observed": observed,
            "mismatches": [],
            "effective": "unknown",
            "unknowns": ["effective target runtime is unknown; stale or unsupported runtime evidence ignored"],
        });
    }
    let harness = record.get("harness").and_then(Value::as_str).unwrap_or("");
    let adapter = runtime.get("adapter").unwrap_or(&Value::Null);
    let adapter_harness = adapter.get("harness").and_then(Value::as_str);
    if adapter_harness != Some(harness) {
        return json!({
            "schema_version": INSPECTION_SCHEMA,
            "status": "unknown",
            "reason": format!(
                "runtime adapter evidence '{}' does not match delegation harness '{harness}'",
                adapter_harness.unwrap_or("missing")
            ),
            "evidence_current": false,
            "requested": requested,
            "observed": observed,
            "mismatches": [],
            "effective": "unknown",
            "unknowns": ["adapter and delegation harness disagree; runtime evidence is not trusted"],
        });
    }
    let recorded_evidence = adapter
        .get("evidence_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let current_evidence = current_evidence_id(harness);
    if recorded_evidence != current_evidence {
        return json!({
            "schema_version": INSPECTION_SCHEMA,
            "status": "unknown",
            "reason": format!(
                "recorded adapter evidence '{recorded_evidence}' is not current (current '{current_evidence}'); prior runtime evidence is not trusted"
            ),
            "evidence_current": false,
            "requested": requested,
            "observed": observed,
            "mismatches": [],
            "effective": "unknown",
            "unknowns": ["adapter audit evidence changed since the record was written; requested runtime is not treated as verified"],
        });
    }
    let applied = observed.get("applied").and_then(Value::as_array);
    let mut mismatches = Vec::new();
    for option in ["model", "provider", "reasoning"] {
        let Some(requested_value) = requested.get(option).and_then(Value::as_str) else {
            continue;
        };
        let observed_value = applied
            .and_then(|rows| {
                rows.iter()
                    .find(|row| row.get("option").and_then(Value::as_str) == Some(option))
            })
            .and_then(|row| row.get("value").and_then(Value::as_str));
        if observed_value != Some(requested_value) {
            mismatches.push(json!({
                "option": option,
                "requested": requested_value,
                "observed": observed_value,
            }));
        }
    }
    let unknowns = runtime.get("unknowns").cloned().unwrap_or(json!([]));
    if !mismatches.is_empty() {
        return json!({
            "schema_version": INSPECTION_SCHEMA,
            "status": "mismatch",
            "reason": "recorded launch observation differs from requested runtime; do not rely on results as the requested selection",
            "evidence_current": true,
            "evidence_id": recorded_evidence,
            "requested": requested,
            "observed": observed,
            "mismatches": mismatches,
            "effective": "unknown",
            "unknowns": unknowns,
        });
    }
    let has_request = ["model", "provider", "reasoning"].iter().any(|option| {
        requested
            .get(*option)
            .is_some_and(|value| value.is_string())
    });
    json!({
        "schema_version": INSPECTION_SCHEMA,
        "status": if has_request { "matched" } else { "default" },
        "reason": if has_request {
            "requested options are present in the recorded StateRoot launch argv; effective target runtime remains unknown"
        } else {
            "no runtime options were requested; default launch argv preserved; effective target runtime remains unknown"
        },
        "evidence_current": true,
        "evidence_id": recorded_evidence,
        "requested": requested,
        "observed": observed,
        "mismatches": [],
        "effective": "unknown",
        "unknowns": unknowns,
    })
}

/// Compact decision support beside the raw record: which selector addresses
/// this attempt, whether the existing worker link is verified, the recorded
/// depth allowance, runtime evidence status and every explicit unknown.
/// Facts only — the agent chooses its coordination surface.
pub(crate) fn coordination(record: &Value, worker: &Value) -> Value {
    let runtime = inspect_record(record);
    let runtime_status = runtime["status"].as_str().unwrap_or("unknown");
    let selector = record["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(|id| format!("delegate:{id}"));
    let address = worker.get("address").and_then(Value::as_str);
    let worker_reason = worker
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("no verified worker address available");
    let worker_link = json!({
        "status": if address.is_some() { "verified" } else { "unknown" },
        "address": address,
        "reason": if address.is_some() { Value::Null } else { json!(worker_reason) },
    });
    let depth = match (
        record["worker_depth"].as_u64(),
        record["max_depth"].as_u64(),
    ) {
        (Some(worker_depth), Some(max_depth)) => json!({
            "worker_depth": worker_depth,
            "max_depth": max_depth,
            "remaining": max_depth.saturating_sub(worker_depth),
        }),
        _ => Value::Null,
    };
    let mut unknowns = Vec::new();
    if address.is_none() {
        unknowns.push(format!("worker link unknown: {worker_reason}"));
    }
    if depth.is_null() {
        unknowns.push(
            "delegation depth allowance is unknown (older record omits worker_depth/max_depth)"
                .to_string(),
        );
    }
    if record["attempt"].as_u64().is_none() {
        unknowns.push(
            "delegation attempt identity is unknown (older record omits attempt)".to_string(),
        );
    }
    match runtime_status {
        "unknown" => unknowns.push(format!(
            "runtime evidence unknown: {}",
            runtime["reason"]
                .as_str()
                .unwrap_or("runtime evidence unavailable")
        )),
        "mismatch" => unknowns.push(
            "recorded launch observation differs from requested runtime; do not rely on results as the requested selection"
                .to_string(),
        ),
        _ => {}
    }
    json!({
        "schema_version": COORDINATION_SCHEMA,
        "selector": selector,
        "worker_link": worker_link,
        "depth": depth,
        "runtime_status": runtime_status,
        "unknowns": unknowns,
    })
}

pub(crate) fn summary_line(inspection: &Value) -> String {
    match inspection["status"].as_str().unwrap_or("unknown") {
        "mismatch" => {
            let parts = inspection["mismatches"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|row| {
                    format!(
                        "{} requested '{}' observed '{}'",
                        row["option"].as_str().unwrap_or("runtime"),
                        row["requested"].as_str().unwrap_or(""),
                        row["observed"].as_str().unwrap_or("missing"),
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("mismatch — {parts}; do not rely on results as the requested selection")
        }
        "matched" => {
            let requested = &inspection["requested"];
            let parts = ["model", "provider", "reasoning"]
                .iter()
                .filter_map(|option| {
                    requested[option]
                        .as_str()
                        .map(|value| format!("{option}={value}"))
                })
                .collect::<Vec<_>>()
                .join(" ");
            format!(
                "matched — requested {parts} applied in launch argv; effective target runtime unknown"
            )
        }
        "default" => {
            "default — no runtime options requested; target-effective runtime unknown".to_string()
        }
        _ => format!(
            "unknown — {}",
            inspection["reason"]
                .as_str()
                .unwrap_or("runtime evidence unavailable")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(
        model: Option<&str>,
        provider: Option<&str>,
        reasoning: Option<&str>,
    ) -> RuntimeRequest {
        RuntimeRequest::new(model, provider, reasoning).expect("valid request")
    }

    #[test]
    fn unsafe_option_values_are_rejected_before_argv_building() {
        for (option, value) in [
            ("model", "-flaglike"),
            ("provider", "bad value"),
            ("reasoning", "high;rm"),
            ("model", "quote\"injection"),
            ("provider", ""),
        ] {
            assert!(
                RuntimeRequest::new(
                    (option == "model").then_some(value),
                    (option == "provider").then_some(value),
                    (option == "reasoning").then_some(value),
                )
                .is_err(),
                "{option}={value:?} must be rejected"
            );
        }
    }

    #[test]
    fn supported_selection_maps_to_safe_args_and_records_requested_vs_observed() {
        let request = request(Some("claude-sonnet-4-5"), None, Some("high"));
        let prepared = prepare("claude", "claude", &request, &[], None).expect("prepare");
        assert_eq!(
            prepared.argv_args,
            vec!["--model", "claude-sonnet-4-5", "--effort", "high"]
        );
        let runtime = &prepared.record;
        assert_eq!(runtime["schema_version"], RUNTIME_SCHEMA);
        assert_eq!(runtime["requested"]["model"], "claude-sonnet-4-5");
        assert_eq!(runtime["requested"]["provider"], Value::Null);
        assert_eq!(runtime["requested"]["reasoning"], "high");
        assert_eq!(
            runtime["observed"]["applied"][0]["argv"],
            json!(["--model", "claude-sonnet-4-5"])
        );
        assert_eq!(runtime["observed"]["effective"]["model"], "unknown");
        assert_eq!(runtime["adapter"]["audit_status"], "verified");
        assert_eq!(runtime["prerequisites"]["executable"]["status"], "verified");
    }

    #[test]
    fn default_request_preserves_empty_argv_and_marks_defaults() {
        let prepared =
            prepare("claude", "claude", &RuntimeRequest::default(), &[], None).expect("prepare");
        assert!(prepared.argv_args.is_empty());
        let inspection = inspect_record(&json!({"harness": "claude", "runtime": prepared.record}));
        assert_eq!(inspection["status"], "default");
    }

    #[test]
    fn unsupported_and_unknown_options_are_distinguished() {
        let unavailable = prepare(
            "claude",
            "claude",
            &request(None, Some("anthropic"), None),
            &[],
            None,
        )
        .err()
        .expect("provider unavailable for claude")
        .to_string();
        assert!(unavailable.contains("unavailable"), "{unavailable}");

        let unknown = prepare(
            "opencode",
            "opencode",
            &request(Some("x"), None, None),
            &[],
            None,
        )
        .err()
        .expect("opencode runtime audit unknown")
        .to_string();
        assert!(unknown.contains("unknown"), "{unknown}");
        assert!(!unknown.contains("unavailable"), "{unknown}");
    }

    #[test]
    fn codex_provider_and_reasoning_use_audited_mappings() {
        let local = prepare(
            "codex",
            "codex",
            &request(Some("o3"), Some("lmstudio"), Some("high")),
            &[],
            None,
        )
        .expect("codex prepare");
        assert_eq!(
            local.argv_args,
            vec![
                "--model",
                "o3",
                "--oss",
                "--local-provider",
                "lmstudio",
                "-c",
                "model_reasoning_effort=\"high\""
            ]
        );
        let remote = prepare(
            "codex",
            "codex",
            &request(None, Some("openai"), None),
            &[],
            None,
        )
        .expect("codex provider");
        assert_eq!(remote.argv_args, vec!["-c", "model_provider=\"openai\""]);
    }

    #[test]
    fn changing_model_catalog_keeps_explicit_selection_available() {
        let supported = prepare(
            "codebuddy",
            "codebuddy",
            &request(Some("future-model"), None, Some("xhigh")),
            &[],
            None,
        )
        .expect("explicit model and effort");
        assert_eq!(
            supported.argv_args,
            vec!["--model", "future-model", "--effort", "xhigh"]
        );
        let reasoning = prepare(
            "codebuddy",
            "codebuddy",
            &request(None, None, Some("extreme")),
            &[],
            None,
        )
        .err()
        .expect("invalid reasoning must fail")
        .to_string();
        assert!(reasoning.contains("reasoning mismatch"), "{reasoning}");
    }

    #[test]
    fn inspection_trusts_only_current_evidence_and_surfaces_model_mismatch() {
        let stale_schema = inspect_record(&json!({
            "harness": "claude",
            "runtime": {"schema_version": "stateroot.delegation-runtime.v0", "requested": {"model": "a"}}
        }));
        assert_eq!(stale_schema["status"], "unknown");
        assert_eq!(stale_schema["evidence_current"], false);

        let stale_evidence = inspect_record(&json!({
            "harness": "claude",
            "runtime": {
                "schema_version": RUNTIME_SCHEMA,
                "requested": {"model": "a", "provider": null, "reasoning": null},
                "observed": {"applied": [{"option": "model", "value": "a"}]},
                "adapter": {"harness": "claude", "evidence_id": "claude/2.0.0"}
            }
        }));
        assert_eq!(stale_evidence["status"], "unknown");
        assert_eq!(stale_evidence["evidence_current"], false);

        let old_record = inspect_record(&json!({"harness": "claude"}));
        assert_eq!(old_record["status"], "unknown");

        let mismatch = inspect_record(&json!({
            "harness": "claude",
            "runtime": {
                "schema_version": RUNTIME_SCHEMA,
                "requested": {"model": "expected-model", "provider": null, "reasoning": null},
                "observed": {
                    "applied": [{"option": "model", "value": "observed-model"}],
                    "effective": {"model": "unknown"}
                },
                "adapter": {"harness": "claude", "evidence_id": "claude/2.1.337"},
                "unknowns": []
            }
        }));
        assert_eq!(mismatch["status"], "mismatch");
        assert_eq!(mismatch["mismatches"][0]["requested"], "expected-model");
        assert_eq!(mismatch["mismatches"][0]["observed"], "observed-model");
        assert!(summary_line(&mismatch).contains("do not rely"));
        assert!(summary_line(&mismatch).contains("expected-model"));
    }

    #[test]
    fn retry_merge_preserves_prior_opt_in_values_when_caller_omits_them() {
        let prior = request(Some("m1"), Some("p1"), Some("high"));
        let merged = RuntimeRequest::default().with_defaults_from(Some(&prior));
        assert_eq!(merged, prior);
        let explicit = request(Some("m2"), None, None).with_defaults_from(Some(&prior));
        assert_eq!(explicit, request(Some("m2"), Some("p1"), Some("high")));
        let fingerprint = request_fingerprint("claude", "task", None, &prior);
        assert_eq!(fingerprint["runtime"]["model"], "m1");
        assert!(
            request_fingerprint("claude", "task", None, &RuntimeRequest::default())
                .get("runtime")
                .is_none()
        );
    }

    #[test]
    fn coordination_reports_verified_worker_link_and_depth() {
        let record = json!({
            "id": "worker-a",
            "attempt": 2,
            "worker_depth": 1,
            "max_depth": 2,
            "remaining": 1,
            "harness": "claude"
        });
        let worker = json!({
            "address": "abc123",
            "session": "native-a",
            "fork": null,
            "source": "launch",
            "route": "native queue"
        });
        let report = coordination(&record, &worker);
        assert_eq!(report["schema_version"], COORDINATION_SCHEMA);
        assert_eq!(report["selector"], "delegate:worker-a");
        assert_eq!(report["worker_link"]["status"], "verified");
        assert_eq!(report["worker_link"]["address"], "abc123");
        assert_eq!(report["worker_link"]["reason"], Value::Null);
        assert_eq!(report["depth"]["remaining"], 1);
        assert_eq!(report["runtime_status"], "unknown");
        let unknowns = report["unknowns"].as_array().unwrap();
        assert!(unknowns.iter().any(|n| n
            .as_str()
            .unwrap_or("")
            .contains("runtime evidence unknown")));
        assert!(!unknowns
            .iter()
            .any(|n| n.as_str().unwrap_or("").contains("worker link unknown")));
    }

    #[test]
    fn coordination_makes_older_unknowns_explicit() {
        let record = json!({"harness": "claude"});
        let worker = json!({"reason": "no native session observed for this attempt"});
        let report = coordination(&record, &worker);
        assert_eq!(report["selector"], Value::Null);
        assert_eq!(report["worker_link"]["status"], "unknown");
        assert_eq!(report["worker_link"]["address"], Value::Null);
        assert_eq!(report["depth"], Value::Null);
        let unknowns = report["unknowns"].as_array().unwrap();
        for needle in [
            "worker link unknown: no native session observed for this attempt",
            "depth allowance is unknown",
            "attempt identity is unknown",
            "runtime evidence unknown",
        ] {
            assert!(
                unknowns
                    .iter()
                    .any(|n| n.as_str().unwrap_or("").contains(needle)),
                "missing {needle}: {report}"
            );
        }
    }

    #[test]
    fn coordination_surfaces_runtime_mismatch_as_an_unknown() {
        let record = json!({
            "id": "mismatch",
            "attempt": 1,
            "worker_depth": 1,
            "max_depth": 4,
            "harness": "claude",
            "runtime": {
                "schema_version": RUNTIME_SCHEMA,
                "requested": {"model": "expected", "provider": null, "reasoning": null},
                "observed": {"applied": [{"option": "model", "value": "other"}]},
                "adapter": {"harness": "claude", "evidence_id": "claude/2.1.337"}
            }
        });
        let report = coordination(&record, &json!({"address": "peer-a"}));
        assert_eq!(report["runtime_status"], "mismatch");
        assert!(report["unknowns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap_or("").contains("do not rely")));
    }
}
