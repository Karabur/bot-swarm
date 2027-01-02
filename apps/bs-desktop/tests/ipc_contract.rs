//! The IPC contract between the desktop host and its WebViews (skins, the Skin SDK and the
//! trusted Core pages).
//!
//! Casing convention (review-3 U1): every `#[tauri::command]` takes snake_case argument names,
//! so the keys a page sends are the Rust parameter names, byte for byte. Tauri's default would
//! expect camelCase, and a mix of the two made most SDK calls fail with "missing key".
//!
//! Contract files (review-3 section 8 item 8). This test writes two files that the Skin SDK's
//! `tests/contract.test.ts` checks the SDK and the trusted pages against:
//!
//! - `packages/skin-sdk/contract/host-commands.json`: every command, parsed from the
//!   `#[tauri::command]` signatures in `src/`, with its argument names, Rust types, whether each
//!   is optional, and the return type.
//! - `packages/skin-sdk/contract/responses.json`: one sample result per skin-facing command,
//!   built from the real Rust response types and serialized by serde.
//!
//! The test fails when a checked-in file is stale. Regenerate both with
//! `BS_UPDATE_CONTRACT=1 cargo test -p bs-desktop --test ipc_contract`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

fn src_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn rust_sources() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![src_dir()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

#[test]
fn every_command_uses_snake_case_argument_names() {
    let mut offenders = Vec::new();
    let mut seen = 0usize;
    for path in rust_sources() {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if !trimmed.starts_with("#[tauri::command") {
                continue;
            }
            seen += 1;
            if trimmed != r#"#[tauri::command(rename_all = "snake_case")]"# {
                offenders.push(format!("{}:{}: {trimmed}", path.display(), idx + 1));
            }
        }
    }
    assert!(
        seen > 0,
        "no #[tauri::command] found under {}",
        src_dir().display()
    );
    assert!(
        offenders.is_empty(),
        "every command must use #[tauri::command(rename_all = \"snake_case\")]:\n{}",
        offenders.join("\n")
    );
}

/// `bot_save_workspace` takes the raw `bot.toml` the SDK editor sends (review-3 U2).
#[test]
fn bot_save_accepts_raw_bot_toml_or_a_parsed_manifest() -> anyhow::Result<()> {
    use bs_desktop::ipc_commands::resolve_bot_manifest_arg;

    let raw = "name = \"Helper\"\nharness = \"claude\"\nmax_concurrent_sessions = 2\n";
    let parsed = resolve_bot_manifest_arg(None, Some(raw.to_owned()))?;
    assert_eq!(parsed.name, "Helper");
    assert_eq!(parsed.max_concurrent_sessions, 2);

    let again = resolve_bot_manifest_arg(Some(parsed.clone()), None)?;
    assert_eq!(again.name, parsed.name);

    let bad = resolve_bot_manifest_arg(None, Some("name = ".to_owned()));
    assert!(
        bad.is_err_and(|e| e.to_string().contains("bot.toml is not valid")),
        "invalid TOML must be refused with a clear error"
    );
    assert!(resolve_bot_manifest_arg(None, None).is_err());
    assert!(resolve_bot_manifest_arg(Some(parsed), Some(raw.to_owned())).is_err());
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Contract files
// ---------------------------------------------------------------------------------------------

fn contract_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/skin-sdk/contract")
}

/// Compares `value` with the checked-in file, or rewrites it when `BS_UPDATE_CONTRACT=1`.
fn check_or_update(file: &str, value: &serde_json::Value) -> anyhow::Result<()> {
    let path = contract_dir().join(file);
    let mut rendered = serde_json::to_string_pretty(value)?;
    rendered.push('\n');
    if std::env::var("BS_UPDATE_CONTRACT").is_ok_and(|v| v == "1") {
        fs::create_dir_all(contract_dir())?;
        fs::write(&path, rendered)?;
        return Ok(());
    }
    let on_disk = fs::read_to_string(&path).unwrap_or_default();
    let parsed: serde_json::Value = serde_json::from_str(&on_disk).unwrap_or_default();
    assert!(
        &parsed == value,
        "{} is stale. The host IPC contract changed: run \
         `BS_UPDATE_CONTRACT=1 cargo test -p bs-desktop --test ipc_contract`, then fix the \
         Skin SDK until `npm test` passes.",
        path.display()
    );
    Ok(())
}

/// Parameters Tauri injects itself; a page never sends them.
fn is_injected(ty: &str) -> bool {
    [
        "State<",
        "AppHandle",
        "WebviewWindow",
        "Window",
        "Webview",
        "tauri::",
    ]
    .iter()
    .any(|p| ty.starts_with(p))
}

/// Splits `s` on commas that are not inside `<>`, `()` or `[]`.
fn split_top_level(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for ch in s.chars() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                out.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(ch);
    }
    out.push(cur);
    out.into_iter()
        .map(|p| p.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|p| !p.is_empty())
        .collect()
}

#[derive(Debug)]
struct ParsedCommand {
    name: String,
    file: String,
    args: BTreeMap<String, (String, bool)>,
    returns: String,
}

/// Reads every `#[tauri::command]` function in `src/`.
fn parse_commands() -> anyhow::Result<Vec<ParsedCommand>> {
    let mut out = Vec::new();
    for path in rust_sources() {
        let text = fs::read_to_string(&path)?;
        let file = path
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut rest = text.as_str();
        while let Some(pos) = rest.find("\n#[tauri::command") {
            rest = &rest[pos + 1..];
            let fn_pos = rest
                .find("fn ")
                .ok_or_else(|| anyhow::anyhow!("command attribute without fn in {file}"))?;
            let after_fn = &rest[fn_pos + 3..];
            let open = after_fn
                .find('(')
                .ok_or_else(|| anyhow::anyhow!("fn without params in {file}"))?;
            let name = after_fn[..open].trim().to_owned();
            // Find the matching `)` of the parameter list.
            let mut depth = 0i32;
            let mut close = None;
            for (i, ch) in after_fn[open..].char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            close = Some(open + i);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let close = close.ok_or_else(|| anyhow::anyhow!("unclosed params of {name}"))?;
            let mut args = BTreeMap::new();
            for param in split_top_level(&after_fn[open + 1..close]) {
                let Some((arg, ty)) = param.split_once(':') else {
                    continue;
                };
                let (arg, ty) = (arg.trim().trim_start_matches("mut ").to_owned(), ty.trim());
                if is_injected(ty) {
                    continue;
                }
                args.insert(arg, (ty.to_owned(), ty.starts_with("Option<")));
            }
            let tail = &after_fn[close + 1..];
            let body = tail.find('{').unwrap_or(tail.len());
            let returns = tail[..body]
                .trim()
                .trim_start_matches("->")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            out.push(ParsedCommand {
                name,
                file: file.clone(),
                args,
                returns,
            });
            rest = &after_fn[close..];
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Command names listed in `generate_handler![...]` in `src/lib.rs`.
fn registered_commands() -> anyhow::Result<BTreeSet<String>> {
    let lib = fs::read_to_string(src_dir().join("lib.rs"))?;
    let start = lib
        .find("generate_handler![")
        .ok_or_else(|| anyhow::anyhow!("no generate_handler! in lib.rs"))?;
    let block = &lib[start + "generate_handler![".len()..];
    let end = block
        .find(']')
        .ok_or_else(|| anyhow::anyhow!("unclosed generate_handler!"))?;
    Ok(block[..end]
        .split(',')
        .filter_map(|entry| entry.trim().rsplit("::").next().map(str::to_owned))
        .filter(|name| !name.is_empty())
        .collect())
}

#[test]
fn host_command_manifest_is_current() -> anyhow::Result<()> {
    let commands = parse_commands()?;
    let defined: BTreeSet<String> = commands.iter().map(|c| c.name.clone()).collect();
    assert_eq!(
        defined.len(),
        commands.len(),
        "two #[tauri::command] functions share a name"
    );
    assert_eq!(
        defined,
        registered_commands()?,
        "every #[tauri::command] must be registered in generate_handler! and vice versa"
    );

    let mut map = serde_json::Map::new();
    for cmd in &commands {
        let args: serde_json::Map<String, serde_json::Value> = cmd
            .args
            .iter()
            .map(|(name, (ty, optional))| {
                (
                    name.clone(),
                    serde_json::json!({ "type": ty, "optional": optional }),
                )
            })
            .collect();
        map.insert(
            cmd.name.clone(),
            serde_json::json!({ "file": cmd.file, "args": args, "returns": cmd.returns }),
        );
    }
    let manifest = serde_json::json!({
        "_generated": "by apps/bs-desktop/tests/ipc_contract.rs; do not edit",
        "arg_casing": "snake_case",
        "commands": map,
    });
    check_or_update("host-commands.json", &manifest)
}

/// Serializes `value` the way Tauri returns it to a page.
fn wire<T: serde::Serialize>(value: T) -> anyhow::Result<serde_json::Value> {
    Ok(serde_json::to_value(value)?)
}

/// Deserializes a sample into the real Rust type and serializes it back, so the fixture is
/// exactly what the host sends (defaults and renames included).
fn roundtrip<T: serde::de::DeserializeOwned + serde::Serialize>(
    sample: serde_json::Value,
) -> anyhow::Result<serde_json::Value> {
    wire(serde_json::from_value::<T>(sample)?)
}

#[test]
fn host_response_fixtures_are_current() -> anyhow::Result<()> {
    use bs_desktop::ipc_commands::*;
    use bs_proto::{BotId, ProjectId, SessionId};
    use bs_sandbox::{MergeOutcome, WorktreeSummary};

    let sid = || SessionId::new("sess_contract_1");
    let manifest: bs_proto::BotManifest = toml::from_str(
        "name = \"Main\"\nharness = \"claude\"\nmax_concurrent_sessions = 2\n\n\
         [[triggers]]\nkind = \"timer\"\ncron = \"0 9 * * 1-5\"\n\
         action = { session_prompt = \"Morning summary\" }\n",
    )?;

    let mut r = BTreeMap::new();
    r.insert(
        "chat_send_message",
        wire(ChatSendResponse {
            session_id: sid(),
            output_text: String::new(),
            summary: String::new(),
            final_state: "queued".to_owned(),
        })?,
    );
    r.insert(
        "group_chat_post",
        wire(GroupChatPostResponse {
            msg_id: "msg_1".to_owned(),
            woken_bots: vec![BotId::new("bot_main")],
            woken_sessions: vec![sid()],
            paused_for_turn_limit: false,
            pause_banner: None,
            consecutive_bot_turns: 1,
        })?,
    );
    let history_msg = |kind: &str, body: &str| ChatHistoryMessage {
        msg_id: format!("ev_{kind}"),
        sender_kind: kind.to_owned(),
        sender_id: if kind == "user" { "user" } else { "bot_main" }.to_owned(),
        sender_name: Some("Main".to_owned()),
        body: body.to_owned(),
        created_at_ms: 1,
        mentions: Vec::new(),
        task_callback: None,
        attachments: Vec::new(),
        source: None,
        source_label: None,
    };
    r.insert(
        "chat_history",
        wire(ChatHistoryResponse {
            session_id: Some(sid()),
            messages: vec![
                history_msg("user", "Hello"),
                ChatHistoryMessage {
                    attachments: vec![bs_proto::ChatAttachment {
                        id: "att_01jz0000000000000000000000".to_owned(),
                        label: "image 1".to_owned(),
                        mime: "image/png".to_owned(),
                        size: 2048,
                        name: Some("shot.png".to_owned()),
                    }],
                    ..history_msg("user", "What is in [image 1]?")
                },
                ChatHistoryMessage {
                    task_callback: Some(bs_core::TaskCallbackEvent {
                        task_session_id: SessionId::new("sess_task_1"),
                        title: "Fix tax".to_owned(),
                        status: bs_proto::SessionState::Completed,
                        summary: "Done".to_owned(),
                        worktree_branch: Some("bs/main/fix".to_owned()),
                        delegated_to: None,
                    }),
                    ..history_msg("system", "Done")
                },
            ],
        })?,
    );
    r.insert(
        "chat_list",
        wire(vec![
            ChatListItem {
                session_id: SessionId::new("sess_new_1"),
                project_id: None,
                title: "New chat".to_owned(),
                last_text: None,
                last_from_user: false,
                created_at_ms: 3,
                updated_at_ms: 3,
                finished_at_ms: None,
            },
            ChatListItem {
                session_id: sid(),
                project_id: Some(ProjectId::new("proj_contract")),
                title: "Plan the release".to_owned(),
                last_text: Some("The plan is ready. Shall I start?".to_owned()),
                last_from_user: false,
                created_at_ms: 1,
                updated_at_ms: 2,
                finished_at_ms: Some(2),
            },
        ])?,
    );
    r.insert(
        "crew_settings_get",
        wire(bs_desktop::crew_commands::CrewSettings {
            bot_order: vec![BotId::new("bot_main")],
            project_order: vec![ProjectId::new("proj_contract")],
            faces: BTreeMap::from([(
                BotId::new("bot_main"),
                bs_desktop::crew_commands::BotFaceChoice {
                    shape: 1,
                    look: 2,
                    color: 3,
                },
            )]),
        })?,
    );
    r.insert(
        "crew_search_messages",
        wire(vec![
            bs_desktop::crew_commands::MessageHitView {
                session_id: Some(sid()),
                bot_id: Some(BotId::new("bot_main")),
                project_id: Some(ProjectId::new("proj_contract")),
                msg_id: "ev_7".to_owned(),
                from_user: false,
                snippet: "The plan is ready.".to_owned(),
                created_at_ms: 2,
            },
            bs_desktop::crew_commands::MessageHitView {
                session_id: None,
                bot_id: None,
                project_id: Some(ProjectId::new("proj_contract")),
                msg_id: "msg_1".to_owned(),
                from_user: true,
                snippet: "Who has the plan?".to_owned(),
                created_at_ms: 1,
            },
        ])?,
    );
    r.insert(
        "bot_grants_list",
        wire(vec![bs_runtime::access::AccessGrantView {
            id: "grant_1".to_owned(),
            scope: bs_security::GrantScope::Bot,
            scope_id: "bot_main".to_owned(),
            kind: "path".to_owned(),
            summary: "Read the folder /Users/me/finance-export".to_owned(),
            created_at_ms: 1,
        }])?,
    );
    r.insert(
        "chat_commands_list",
        wire(vec![bs_desktop::chat_commands::ChatCommandSpec {
            name: "new".to_owned(),
            description: "Start a new chat with this Bot (this one stays in the list)".to_owned(),
            args_hint: Some("<title>".to_owned()),
            badge: Some("Bot Swarm".to_owned()),
            takes_args: false,
        }])?,
    );
    r.insert(
        "chat_command_run",
        wire(bs_desktop::chat_commands::ChatCommandResult::NewSession {
            session_id: SessionId::new("sess_new_1"),
            reused: false,
        })?,
    );
    r.insert(
        "group_chat_history",
        wire(vec![
            ChatHistoryMessage {
                mentions: vec!["reviewer".to_owned()],
                ..history_msg("bot", "Looks good @reviewer")
            },
            ChatHistoryMessage {
                sender_id: "telegram:42001".to_owned(),
                sender_name: Some("Alice (@alice)".to_owned()),
                source: Some("telegram".to_owned()),
                source_label: Some("Telegram".to_owned()),
                ..history_msg("user", "From Telegram")
            },
        ])?,
    );
    r.insert(
        "chat_attachment_get",
        wire(bs_desktop::chat_attachments::ChatAttachmentData {
            mime: "image/png".to_owned(),
            data_url: "data:image/png;base64,iVBORw0KGgo=".to_owned(),
            size: 8,
        })?,
    );
    r.insert(
        "chat_image_get",
        wire(bs_desktop::chat_attachments::ChatAttachmentData {
            mime: "image/png".to_owned(),
            data_url: "data:image/png;base64,iVBORw0KGgo=".to_owned(),
            size: 8,
        })?,
    );
    r.insert(
        "session_spawn_task",
        wire(SpawnTaskResponse { session_id: sid() })?,
    );
    r.insert(
        "worktree_get_diff",
        wire(WorktreeSummary {
            changed_files: vec!["src/tax.rs".to_owned()],
            porcelain_status: String::new(),
            unified_diff: "--- a/src/tax.rs\n+++ b/src/tax.rs\n+round_half_up()\n".to_owned(),
        })?,
    );
    r.insert(
        "worktree_merge",
        wire(WorktreeMergeView::from_merge(
            sid(),
            MergeOutcome::MergedCleanly {
                commit_sha: "0123456789abcdef0123".to_owned(),
            },
            true,
        ))?,
    );
    r.insert(
        "worktree_discard",
        wire(WorktreeMergeView {
            session_id: sid(),
            outcome: WorktreeActionOutcome::Discarded,
            commit_sha: None,
            conflicting_files: Vec::new(),
            worktree_removed: true,
            message: "Discarded: worktree and branch bs/main/fix deleted; nothing was merged."
                .to_owned(),
        })?,
    );
    r.insert(
        "catalog_list",
        roundtrip::<Vec<CatalogWithItems>>(serde_json::json!([{
            "descriptor": {
                "catalog_id": "workflows",
                "plugin_id": "plugin-workflows",
                "title": "Workflows",
                "launch_schema": [{ "name": "prompt", "label": "Prompt", "kind": "prompt", "required": true }],
            },
            "items": [{ "id": "code-review", "title": "Code review", "inputs": [] }],
            "load_errors": [{ "file": "broken.yaml", "reason": "missing field `name`" }],
        }]))?,
    );
    r.insert(
        "catalog_launch",
        wire(CatalogLaunchResponse {
            session_id: sid(),
            status: "queued".to_owned(),
            workflow_id: Some("code-review".to_owned()),
        })?,
    );
    r.insert(
        "bot_read_workspace",
        wire(BotWorkspaceView {
            bot_id: BotId::new("bot_main"),
            project_id: Some(ProjectId::new("proj_contract")),
            workspace_path: "/tmp/bots/main".to_owned(),
            manifest: manifest.clone(),
            bot_toml: toml::to_string_pretty(&manifest)?,
            soul_md: "# Soul".to_owned(),
            agents_md: "# Agents".to_owned(),
            recent_memories: vec![MemoryEntryView {
                file_name: "2026-12-01.md".to_owned(),
                content: "Remember the tax rules".to_owned(),
                modified_ms: Some(1),
            }],
        })?,
    );
    r.insert(
        "bot_save_workspace",
        wire(BotSaveResponse {
            bot_id: BotId::new("bot_main"),
            sha256: "0123456789abcdef0123456789abcdef".to_owned(),
            workspace_path: "/tmp/bots/main".to_owned(),
            pending_config_trust: false,
            pending_reason: None,
        })?,
    );
    let model_view = |pending: bool| {
        use bs_desktop::model_commands::{BotModelView, ModelChoiceView, ModelProviderView};
        use bs_proto::ReasoningEffort;
        BotModelView {
            bot_id: BotId::new("bot_main"),
            project_id: Some(ProjectId::new("proj_contract")),
            provider: "claude".to_owned(),
            model: Some("claude-fable-5-2".to_owned()),
            effort: Some(ReasoningEffort::High),
            pending_config_trust: pending,
            pending_reason: pending
                .then(|| "This window is not part of Bot Swarm's own UI.".to_owned()),
            providers: vec![ModelProviderView {
                id: "claude".to_owned(),
                label: "Claude".to_owned(),
                installed: true,
                custom_models: true,
                models: vec![ModelChoiceView {
                    id: "claude-fable-5-2".to_owned(),
                    label: "Claude Fable 5.2".to_owned(),
                    efforts: ReasoningEffort::ALL.to_vec(),
                }],
            }],
        }
    };
    r.insert("bot_model_options", wire(model_view(false))?);
    r.insert("bot_set_model", wire(model_view(true))?);
    r.insert(
        "project_save_manifest",
        wire(ProjectSaveResponse {
            project_id: ProjectId::new("proj_contract"),
            sha256: "0123456789abcdef0123456789abcdef".to_owned(),
            project_toml_path: "/tmp/proj/project.toml".to_owned(),
            pending_config_trust: true,
            pending_reason: Some("This window is not part of Bot Swarm's own UI.".to_owned()),
        })?,
    );
    let attach_response = |pending: bool| ProjectSaveResponse {
        project_id: ProjectId::new("proj_contract"),
        sha256: "0123456789abcdef0123456789abcdef".to_owned(),
        project_toml_path: "/tmp/proj/project.toml".to_owned(),
        pending_config_trust: pending,
        pending_reason: None,
    };
    r.insert("project_attach_bot", wire(attach_response(false))?);
    r.insert("project_detach_bot", wire(attach_response(false))?);
    r.insert("project_set_icon", wire(attach_response(false))?);
    r.insert(
        "project_delete",
        wire(ProjectDeleteResponse {
            project_id: ProjectId::new("proj_contract"),
            name: "Contract".to_owned(),
            cancelled_sessions: 1,
            deleted_sessions: 2,
            workspace_removed: true,
        })?,
    );
    r.insert(
        "bot_list_all",
        wire(vec![BotListItem {
            bot_id: BotId::new("bot_main"),
            name: "Main Coordinator".to_owned(),
            role: Some("Lead Orchestrator".to_owned()),
            scope_project_id: None,
            project_ids: vec![ProjectId::new("proj_contract")],
            workspace_path: "/tmp/home/.bot-swarm/bots/main".to_owned(),
            pending_config_trust: false,
            paused: false,
        }])?,
    );
    r.insert(
        "project_read_manifest",
        wire(Some(ProjectManifestView {
            project_id: ProjectId::new("proj_contract"),
            repo_path: Some("/tmp/repo".to_owned()),
            manifest: toml::from_str(
                "project_id = \"proj_contract\"\nname = \"Contract\"\n\
                 bots = [\"bot_main\"]\n\n\
                 [[context]]\nkind = \"local_dir\"\npath = \"docs\"\n",
            )?,
            project_toml_path: "/tmp/repo/.bot-swarm/project.toml".to_owned(),
            pending_config_trust: false,
        }))?,
    );
    r.insert(
        "plugin_get_settings",
        roundtrip::<PluginSettingsView>(serde_json::json!({
            "plugin_id": "skin-iron-hud",
            "schema": { "eye_idle_color": { "type": "string", "label": "Eye colour" } },
            "values": { "eye_idle_color": "#22d3ee" },
        }))?,
    );
    let skin = SkinDescriptor {
        id: "skin-classic-dashboard".to_owned(),
        name: "Classic Dashboard".to_owned(),
        description: None,
        layer: "bundled".to_owned(),
        active: true,
        polygon_hit_test: false,
        permissions: bs_plugins::ExtensionPermissions {
            net: vec!["api.example.com".to_owned()],
            ..Default::default()
        },
        trusted: true,
    };
    r.insert("skin_list_available", wire(vec![skin.clone()])?);
    r.insert("skin_activate", wire(skin)?);
    r.insert(
        "approvals_state",
        wire(bs_desktop::approval_inbox::ApprovalsState {
            waiting: vec![bs_desktop::approval_inbox::PendingApproval {
                key: "self-update:sup_1".to_owned(),
                kind: "self_update",
                bot_id: Some("bot_main".to_owned()),
                project_id: Some("proj_a".to_owned()),
            }],
        })?,
    );
    // The lists of the approval panel (`<ApprovalPanel>`).
    r.insert(
        "self_update_list",
        wire(vec![bs_runtime::self_update::ApprovalView {
            request: serde_json::from_value::<bs_runtime::self_update::UpdateRequest>(
                serde_json::json!({
                    "id": "sup_01",
                    "created_at_ms": 1, "updated_at_ms": 2,
                    "status": "pending_approval",
                    "summary": "Fix the tray",
                    "session_id": "sess_1", "origin_session_id": null,
                    "bot_id": "bot_main", "project_id": "proj_a",
                    "repo_root": "/repo", "branch": "fix", "commit": "abcdef1234567890",
                    "base_build_id": "b1", "base_commit": "1234567890ab", "build_id": "b2",
                    "commits": [{ "sha": "abcdef1", "subject": "Fix the tray" }],
                    "reverts": [],
                    "files": [{ "path": "a.rs", "status": "M", "additions": 1, "deletions": 0 }],
                    "flags": [{ "kind": "security", "title": "Security", "paths": ["a.rs"] }],
                    "warnings": ["w"],
                    "build_seconds": 12,
                    "message": null
                }),
            )?,
            diff: "+x".to_owned(),
            diff_truncated: false,
            log_tail: "ok".to_owned(),
        }])?,
    );
    r.insert(
        "approval_list_pending",
        wire(vec![bs_desktop::approval_inbox::ApprovalQueueItem {
            req_id: "chg_1".to_owned(),
            target_package_id: "skin-classic-dashboard".to_owned(),
            rationale: "Make the header blue".to_owned(),
            diff_text: "+a".to_owned(),
            permission_delta: bs_plugins::PermissionDelta {
                added_net: vec!["api.example.com".to_owned()],
                ..Default::default()
            },
            requires_touchid: true,
            bot_id: Some("bot_main".to_owned()),
            session_id: Some("sess_1".to_owned()),
            created_at_ms: 1,
        }])?,
    );
    r.insert(
        "config_trust_list_pending",
        roundtrip::<Vec<PendingConfigTrustItem>>(serde_json::json!([{
            "kind": "bot", "project_id": "proj_a", "bot_id": "bot_main", "name": "Main",
            "config_path": "/p/bot.toml", "sha256": "ab12", "previously_trusted": true,
            "content": "name = \"Main\"", "trigger_count": 1, "context_mount_count": 0,
            "parse_error": null
        }]))?,
    );
    r.insert(
        "workflow_approvals_list",
        roundtrip::<Vec<bs_runtime::workflows::WorkflowApprovalItem>>(serde_json::json!([{
            "session_id": "sess_1", "run_id": "run_1", "workflow_id": "release",
            "step_id": "deploy", "prompt": "Deploy?", "session_title": "Release",
            "bot_id": "bot_main", "project_id": "proj_a", "waiting_since_ms": 1
        }]))?,
    );
    r.insert(
        "upstream_prs_pending",
        roundtrip::<Vec<bs_desktop::upstream_pr_commands::UpstreamPrReview>>(serde_json::json!([{
            "request_id": "upr_1", "package_id": "skin-x",
            "request": {
                "upstream_owner": "o", "upstream_repo": "r", "base_branch": "main",
                "branch_name": "b", "title": "t", "body": "b",
                "files": [["a.css", "body {}"]]
            },
            "redactions": [{ "kind": "email_address", "placeholder": "[email]", "line": 3 }],
            "created_at_ms": 1,
            "state": "awaiting_approval"
        }]))?,
    );
    r.insert(
        "access_requests_pending",
        roundtrip::<Vec<bs_runtime::access::AccessRequestView>>(serde_json::json!([{
            "id": "acc_1", "session_id": "sess_1", "bot_id": "bot_main", "project_id": "proj_a",
            "source": "bot", "kind": "folder", "summary": "Read ~/Documents",
            "reason": "To read the notes", "status": "pending", "grant_scope": null,
            "scopes": ["once", "session", "bot"], "created_at_ms": 1, "resolved_at_ms": null
        }]))?,
    );
    {
        use bs_desktop::browser_commands::BrowserTakeoverView;
        let takeover = BrowserTakeoverView {
            request_id: "bto_1".to_owned(),
            profile_id: "bprof_bot_bot_main".to_owned(),
            tab_id: "tab_1".to_owned(),
            session_id: "sess_1".to_owned(),
            bot_id: Some("bot_main".to_owned()),
            project_id: Some("proj_a".to_owned()),
            reason: "Solve login MFA".to_owned(),
            url: "https://staging.acme.com/login".to_owned(),
            status: "pending".to_owned(),
            created_at_ms: 1,
        };
        r.insert("browser_takeovers_pending", wire(vec![takeover.clone()])?);
        r.insert(
            "browser_takeover_open",
            wire(BrowserTakeoverView {
                status: "active".to_owned(),
                ..takeover
            })?,
        );
        r.insert(
            "browser_takeover_cancel",
            wire(bs_browser::TakeoverResolution {
                request_id: "bto_1".to_owned(),
                status: "cancelled".to_owned(),
                current_url: "https://staging.acme.com/login".to_owned(),
                user_note: Some("Cancelled by user".to_owned()),
            })?,
        );
        let live_tab = bs_browser::BrowserLiveTab {
            tab_id: "tab_1".to_owned(),
            profile_id: "prof_bot_bot_main".to_owned(),
            session_id: "sess_1".to_owned(),
            bot_id: Some("bot_main".to_owned()),
            project_id: Some("proj_a".to_owned()),
            url: "https://staging.acme.com/login".to_owned(),
            title: "Acme Login".to_owned(),
            control: "bot".to_owned(),
            takeover_request_id: None,
            takeover_reason: None,
            takeover_status: None,
            suspended: false,
        };
        let live_frame = bs_browser::BrowserLiveFrame {
            tab_id: "tab_1".to_owned(),
            profile_id: "prof_bot_bot_main".to_owned(),
            jpeg_b64: "/9j/4AAQSkZJRg==".to_owned(),
            width: 1280,
            height: 800,
            url: "https://staging.acme.com/login".to_owned(),
            title: "Acme Login".to_owned(),
            control: "bot".to_owned(),
        };
        r.insert(
            "browser_live_state",
            wire(bs_desktop::browser_commands::BrowserLiveSnapshot {
                tabs: vec![live_tab.clone()],
                active_tab_id: Some("tab_1".to_owned()),
                initial_frame: Some(live_frame),
            })?,
        );
        r.insert(
            "browser_live_take_control",
            wire(bs_browser::BrowserLiveTab {
                control: "user".to_owned(),
                ..live_tab.clone()
            })?,
        );
        r.insert(
            "browser_live_release_control",
            wire(bs_browser::BrowserLiveState {
                tabs: vec![live_tab.clone()],
                active_tab_id: Some("tab_1".to_owned()),
            })?,
        );
        r.insert(
            "browser_live_resume",
            wire(bs_browser::BrowserLiveState {
                tabs: vec![live_tab],
                active_tab_id: Some("tab_1".to_owned()),
            })?,
        );
        r.insert(
            "browser_live_stop",
            wire(bs_browser::BrowserLiveState {
                tabs: Vec::new(),
                active_tab_id: None,
            })?,
        );
    }
    r.insert(
        "package_list_all",
        roundtrip::<Vec<PackageInfoView>>(serde_json::json!([{
            "id": "skin-classic-dashboard",
            "name": "Classic Dashboard",
            "kind": "skin",
            "version": "0.1.0",
            "layer": "local",
            "upgrade_status": { "status": "up_to_date" },
            "has_snapshots": true,
            "trusted": true,
        }, {
            "id": "acme.neon",
            "name": "Neon",
            "kind": "skin",
            "version": "1.0.0",
            "layer": "installed",
            "upgrade_status": { "status": "up_to_date" },
            "has_snapshots": false,
            "trusted": false,
            "review": {
                "verdict": "fail",
                "summary": "Reads document.cookie.",
                "findings": [{ "severity": "high", "file": "index.html", "issue": "Reads document.cookie." }],
                "model": "claude-opus-5-5",
                "reviewed_at_ms": 1,
            },
        }]))?,
    );
    let review = serde_json::json!({
        "verdict": "pass",
        "summary": "No issues found.",
        "findings": [],
        "model": "claude-opus-5-5",
        "reviewed_at_ms": 1,
    });
    r.insert(
        "package_review",
        roundtrip::<bs_core::PackageReview>(review.clone())?,
    );
    r.insert(
        "package_import_zip",
        roundtrip::<Vec<bs_core::PackageImportOutcome>>(serde_json::json!([
            { "outcome": "validation_failed", "errors": ["manifest.toml is missing"] },
            {
                "outcome": "review_failed",
                "package_id": "acme.neon",
                "review": {
                    "verdict": "fail",
                    "summary": "Reads document.cookie.",
                    "findings": [{ "severity": "high", "file": "index.html", "issue": "Reads document.cookie." }],
                    "model": "claude-opus-5-5",
                    "reviewed_at_ms": 1,
                },
            },
            {
                "outcome": "installed",
                "package_id": "acme.neon",
                "version": "1.0.0",
                "kind": "skin",
                "replaced": false,
                "permission_delta": bs_plugins::PermissionDelta::default(),
                "review": review,
            },
        ]))?,
    );
    r.insert(
        "package_rollback",
        wire(PackageRollbackView {
            package_id: "skin-classic-dashboard".to_owned(),
            snapshot_id: "snap_contract_1".to_owned(),
            restored_at_ms: 1,
        })?,
    );
    r.insert(
        "package_export_zip",
        wire(PackageExportView {
            package_id: "skin-classic-dashboard".to_owned(),
            version: "0.1.0".to_owned(),
            layer: "local".to_owned(),
            out_path: None,
            bytes_base64: Some("UEs=".to_owned()),
            size_bytes: 2,
        })?,
    );
    {
        use bs_desktop::project_files_commands::*;
        r.insert(
            "project_files_mounts",
            wire(ProjectFilesMountsView {
                project_id: ProjectId::new("proj_contract"),
                mounts: vec![
                    ProjectFileMount {
                        mount_id: "local_dir".to_owned(),
                        kind: "local_dir".to_owned(),
                        label: "repo".to_owned(),
                        detail: "/tmp/repo".to_owned(),
                        writable: false,
                        remote: false,
                        root_path: Some("/tmp/repo".to_owned()),
                    },
                    ProjectFileMount {
                        mount_id: "project_context".to_owned(),
                        kind: "local_dir".to_owned(),
                        label: "Shared Notes".to_owned(),
                        detail: "Project context notes".to_owned(),
                        writable: true,
                        remote: false,
                        root_path: None,
                    },
                ],
                notices: Vec::new(),
                pending_config_trust: false,
            })?,
        );
        r.insert(
            "project_files_list",
            wire(ProjectFilesListView {
                project_id: ProjectId::new("proj_contract"),
                mount_id: "local_dir".to_owned(),
                subpath: "docs".to_owned(),
                items: vec![ProjectFileEntry {
                    mount_id: "local_dir".to_owned(),
                    uri: "local://local_dir/docs/architecture.md".to_owned(),
                    name: "architecture.md".to_owned(),
                    rel_path: "docs/architecture.md".to_owned(),
                    insert_path: "/tmp/repo/docs/architecture.md".to_owned(),
                    is_dir: false,
                    size_bytes: Some(1024),
                    modified_ms: Some(1_700_000_000_000),
                }],
            })?,
        );
        let sample_file = ProjectFileContentView {
            project_id: ProjectId::new("proj_contract"),
            mount_id: "local_dir".to_owned(),
            mount_kind: "local_dir".to_owned(),
            mount_label: "repo".to_owned(),
            uri: "local://local_dir/docs/architecture.md".to_owned(),
            name: "architecture.md".to_owned(),
            display_path: "docs/architecture.md".to_owned(),
            insert_path: "/tmp/repo/docs/architecture.md".to_owned(),
            writable: false,
            mime_type: "text/markdown".to_owned(),
            content_kind: FileContentKind::Markdown,
            content: "# Architecture\n".to_owned(),
            data_url: None,
            size_bytes: Some(15),
            total_lines: 1,
            truncated: false,
        };
        r.insert("project_files_read", wire(sample_file.clone())?);
        r.insert("project_files_write_note", wire(sample_file)?);
        r.insert(
            "project_files_search",
            wire(ProjectFilesSearchView {
                project_id: ProjectId::new("proj_contract"),
                hits: vec![ProjectFileSearchHit {
                    mount_id: "local_dir".to_owned(),
                    mount_kind: "local_dir".to_owned(),
                    mount_label: "repo".to_owned(),
                    uri: "local://local_dir/docs/architecture.md".to_owned(),
                    name: "architecture.md".to_owned(),
                    display_path: "docs/architecture.md".to_owned(),
                    insert_path: "/tmp/repo/docs/architecture.md".to_owned(),
                    snippet: "# Architecture".to_owned(),
                    score: 60,
                }],
                errors: Vec::new(),
                skipped_remote: false,
            })?,
        );
        r.insert(
            "project_files_recent",
            wire(vec![RecentFileView {
                project_id: ProjectId::new("proj_contract"),
                mount_id: "local_dir".to_owned(),
                mount_kind: "local_dir".to_owned(),
                uri: "local://local_dir/docs/architecture.md".to_owned(),
                name: "architecture.md".to_owned(),
                display_path: "docs/architecture.md".to_owned(),
                insert_path: "/tmp/repo/docs/architecture.md".to_owned(),
                opened_at_ms: 1_700_000_000_000,
            }])?,
        );
        r.insert(
            "project_files_resolve",
            wire(vec![ResolvedProjectFile {
                query: "docs/architecture.md:12".to_owned(),
                mount_id: "local_dir".to_owned(),
                uri: "local://local_dir/docs/architecture.md".to_owned(),
                name: "architecture.md".to_owned(),
                display_path: "docs/architecture.md".to_owned(),
                insert_path: "/tmp/repo/docs/architecture.md".to_owned(),
                line: Some(12),
            }])?,
        );
    }

    let value = serde_json::json!({
        "_generated": "by apps/bs-desktop/tests/ipc_contract.rs; do not edit",
        "responses": r,
    });
    check_or_update("responses.json", &value)
}
