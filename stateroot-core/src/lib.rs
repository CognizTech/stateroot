//! `stateroot-core`: the local-first StateRoot engine.
//!
//! Seeded by lifting the proven pure-local modules from the StateSmith
//! monorepo's `agentdrive-core` (copy-and-own; the monorepo remains upstream
//! reference — drift is deliberate for open-source self-containment).
//!
//! No server anywhere: every module here works against the local filesystem
//! and the harnesses on the machine.

pub mod build_storage;
pub mod canonical;
pub mod config;
pub mod context_pack;
pub mod continuity;
pub mod delegation_status;
pub mod digest_delivery;
pub mod error;
pub mod extensions;
pub mod fidelity;
pub mod finalize_journal;
pub mod fs_lock;
pub mod handoff_bounds;
pub mod handoff_continuity;
pub mod harness_identity;
pub mod harness_install;
pub mod hot_apex;
pub mod learnings;
pub mod local_store;
pub mod mcp_federation;
pub mod memory_federation;
pub mod memory_index;
pub mod obligations;
pub mod observations;
pub mod openclaw_identity;
pub mod path_identity;
pub mod peers;
pub mod persona_injection;
pub mod plan_federation;
pub mod plans;
pub mod presentation;
pub mod proposals;
pub mod roots;
pub mod rules;
pub mod safe_io;
pub mod seed;
pub mod session_identity;
pub mod sessions;
pub mod skill_federation;
pub mod snap_context;
pub mod soul;
pub mod soul_sync;
pub mod state_exchange;
pub mod sync_engine;
pub mod taste_federation;
pub mod telemetry;
pub mod todo_federation;
pub mod tombstones;
pub mod transcripts;
pub mod usage;
pub mod user_profile;
pub mod verification;
pub mod wiki;
