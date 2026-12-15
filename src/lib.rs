// Windows keeps strict `-D warnings` for all lints; non-Windows targets omit Windows-only
// callers (e.g. `shell_core`) and `#[cfg(windows)]` branches inside shared reparse checks.
#![cfg_attr(not(windows), allow(dead_code, clippy::needless_bool))]

pub mod agent_contract;
pub mod agent_journal;
mod agent_mcp;
pub mod agent_rt;
#[cfg(windows)]
mod agent_tasks;
pub mod agent_timing;
pub mod agent_url_policy;
#[cfg(windows)]
pub mod adblock;
pub mod ai;
pub mod ai_migrate;
pub mod ai_workspace;
#[cfg(windows)]
mod attachments;
#[cfg(windows)]
pub mod bookmark_outbox;
pub mod browser_data;
pub mod browser_extensions;
#[cfg(windows)]
pub mod browser_import;
pub mod browser_settings;
pub mod settings_controls;
pub mod browser_site_perms;
pub mod browser_tabs;
#[cfg(all(test, windows))]
mod cargo_test_support;
pub mod channels;
#[cfg(windows)]
pub mod channels_plugin;
pub mod channels_worker;
pub mod context_activity;
pub mod device_service;
pub mod diagnostics;
pub mod download_history;
pub mod download_settings;
#[cfg(windows)]
pub mod durable_download;
pub mod docx_text;
pub mod hwpx_text;
pub mod file_attach;
pub mod folder_picker;
pub mod import_v08;
pub mod integrity;
#[cfg(windows)]
pub mod installed_bookmarks;
#[cfg(windows)]
pub mod installed_history;
#[cfg(windows)]
pub mod installed_permissions;
pub mod local_time;
pub mod mcp_client;
pub mod mcp_config;
pub mod media_compat;
mod episodic_memory;
mod memory_consolidation;
mod semantic_encoder;
mod semantic_recall;
pub mod memory;
pub mod model;
mod office_package;
pub mod omnibox;
pub mod page_context;
pub mod platform;
pub mod pptx_text;
#[cfg(windows)]
pub mod profile_control;
pub mod profile_family;
mod project_folders;
pub mod reader_mode;
pub mod research_compare;
pub mod routines;
mod rrule;
pub mod send_queue;
mod session_artifacts;
#[cfg(windows)]
pub mod shell_core;
#[cfg(windows)]
mod shell_history;
#[cfg(windows)]
mod shell_mcp;
mod shell_notice;
pub mod shortcut_store;
pub mod site_permissions;
pub mod skill_store;
pub mod skills;
pub mod storage;
pub mod tab_sleep;
pub mod update_check;
pub mod usage_report;
pub mod windows_security;
pub mod workspace_sessions;
pub mod xlsx_text;
