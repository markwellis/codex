use std::collections::BTreeMap;
use std::collections::HashSet;

use codex_protocol::models::FunctionCallOutputPayload;
use codex_protocol::models::ResponseItem;
use codex_protocol::models::SandboxPermissions;
use codex_tools::JsonSchema;
use codex_tools::ResponsesApiTool;
use codex_tools::ToolSpec;
use serde::Deserialize;
use serde_json::json;

use crate::function_tool::FunctionCallError;
use crate::tools::context::FunctionToolOutput;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolOutput;
use crate::tools::context::boxed_tool_output;
use crate::tools::handlers::parse_arguments;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ExecCommandMode {
    #[default]
    Standard,
    Bash,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BashArgs {
    cmd: Option<String>,
    sandbox_permissions: Option<SandboxPermissions>,
    justification: Option<String>,
    transcript: Option<String>,
    #[serde(default)]
    background: bool,
    session_id: Option<i32>,
    context: Option<ContextEdit>,
    workdir: Option<String>,
    environment_id: Option<String>,
    timeout_ms: Option<u64>,
    max_output_tokens: Option<usize>,
}

pub(super) enum FreehandCommand {
    Standard,
    Run {
        arguments: String,
        background: bool,
        transcript: Option<String>,
    },
    Poll {
        session_id: i32,
        max_output_tokens: Option<usize>,
    },
    Context(ContextEdit),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ContextEdit {
    #[serde(default)]
    summaries: BTreeMap<String, String>,
    export: Option<String>,
    import: Option<String>,
}

impl ContextEdit {
    pub(super) fn selects_file(&self) -> bool {
        self.export.is_some() || self.import.is_some()
    }

    pub(super) async fn apply(
        self,
        invocation: &ToolInvocation,
    ) -> Result<Box<dyn ToolOutput>, FunctionCallError> {
        if self.selects_file() {
            let (path, export) =
                match (self.export, self.import) {
                    (Some(path), None) if self.summaries.is_empty() => (path, true),
                    (None, Some(path)) if self.summaries.is_empty() => (path, false),
                    _ => return Err(FunctionCallError::RespondToModel(
                        "Supply only one of context.export, context.import or context.summaries."
                            .into(),
                    )),
                };
            let file = super::transcript::TranscriptFile::new(invocation, &path, None)?;
            let result = if export {
                file.export().await?;
                format!("Exported the working transcript to {path}.")
            } else {
                file.import(None).await?;
                "Applied the edited working transcript.".into()
            };
            return Ok(boxed_tool_output(FunctionToolOutput::from_text(
                result,
                Some(true),
            )));
        }

        let session = &invocation.session;
        let snapshot = session.clone_history().await;
        let shell_calls: HashSet<_> = snapshot
            .raw_items()
            .filter_map(|item| match item {
                ResponseItem::FunctionCall {
                    name,
                    call_id,
                    namespace: None,
                    ..
                } if name == "bash" => Some(call_id.as_str()),
                _ => None,
            })
            .collect();

        let mut edits = self.summaries;
        let mut items = snapshot.annotated_items().to_vec();
        let mut listed = Vec::new();
        let mut changed = 0;
        for entry in &mut items {
            let ResponseItem::FunctionCallOutput {
                call_id: Some(id),
                output,
                ..
            } = &mut entry.item
            else {
                continue;
            };
            if !shell_calls.contains(id.as_str()) {
                continue;
            }
            let Some(text) = output.text_content() else {
                continue;
            };
            if let Some(summary) = edits.remove(id) {
                let replacement =
                    format!("[Earlier shell output summarised by the assistant] {summary}");
                if replacement.len() >= text.len() {
                    return Err(FunctionCallError::RespondToModel(format!(
                        "The summary for {id} must be shorter than its current output."
                    )));
                }
                *output = FunctionCallOutputPayload::from_text(replacement);
                changed += 1;
            } else {
                let preview: String = text.chars().take(80).collect();
                listed.push(json!({"call_id": id, "bytes": text.len(), "preview": preview}));
            }
        }
        if !edits.is_empty() {
            return Err(FunctionCallError::RespondToModel(format!(
                "Unknown shell output IDs: {}",
                edits.keys().cloned().collect::<Vec<_>>().join(", ")
            )));
        }
        let result = if changed == 0 {
            json!({"shell_outputs": listed}).to_string()
        } else {
            if !session.allows_auto_compaction()
                || !crate::compact::install_local_checkpoint(
                    session,
                    &invocation.step_context,
                    &snapshot,
                    items,
                )
                .await
            {
                return Err(FunctionCallError::RespondToModel(
                    "The context edit could not be saved against the current history.".into(),
                ));
            }
            format!("Summarised {changed} shell outputs.")
        };
        Ok(boxed_tool_output(FunctionToolOutput::from_text(
            result,
            Some(true),
        )))
    }
}

impl ExecCommandMode {
    pub fn tool_name(self) -> &'static str {
        match self {
            Self::Standard => "exec_command",
            Self::Bash => "bash",
        }
    }

    pub(super) fn spec(self) -> ToolSpec {
        let mut properties = BTreeMap::from([
            ("workdir".to_string(), JsonSchema::string(None)),
            (
                "environment_id".to_string(),
                JsonSchema::string(Some("Defaults to the primary environment.".into())),
            ),
            (
                "timeout_ms".to_string(),
                JsonSchema::number(Some("Optional foreground deadline in milliseconds.".into())),
            ),
            ("max_output_tokens".to_string(), JsonSchema::number(None)),
        ]);
        properties.insert(
            "sandbox_permissions".into(),
            JsonSchema::string_enum(
                vec![json!("use_default"), json!("require_escalated")],
                Some("Defaults to use_default.".into()),
            ),
        );
        properties.insert(
            "justification".into(),
            JsonSchema::string(Some("Required reason for require_escalated.".into())),
        );
        properties.insert("cmd".into(), JsonSchema::string(None));
        properties.insert(
            "background".into(),
            JsonSchema::boolean(Some("Return a session ID if still running.".into())),
        );
        properties.insert(
            "session_id".into(),
            JsonSchema::number(Some("Poll a background session.".into())),
        );
        properties.insert(
            "transcript".into(),
            JsonSchema::string(Some(
                "Editable transcript JSON path for a foreground command.".into(),
            )),
        );
        properties.insert(
            "context".into(),
            JsonSchema::object(
                BTreeMap::from([
                    (
                        "export".into(),
                        JsonSchema::string(Some("Output JSON path.".into())),
                    ),
                    (
                        "import".into(),
                        JsonSchema::string(Some("Edited JSON path.".into())),
                    ),
                    (
                        "summaries".into(),
                        JsonSchema::object(
                            BTreeMap::new(),
                            None,
                            Some(JsonSchema::string(None).into()),
                        ),
                    ),
                ]),
                None,
                Some(false.into()),
            ),
        );
        ToolSpec::Function(ResponsesApiTool {
            name: self.tool_name().into(),
            description: "Supply one of cmd, session_id, or context.".into(),
            strict: false,
            defer_loading: None,
            parameters: JsonSchema::object(properties, Some(vec![]), Some(false.into())),
            output_schema: None,
        })
    }

    pub(super) fn parse(self, arguments: &str) -> Result<FreehandCommand, FunctionCallError> {
        match self {
            Self::Standard => Ok(FreehandCommand::Standard),
            Self::Bash => {
                let args: BashArgs = parse_arguments(arguments)?;
                let sandbox_permissions = args.sandbox_permissions.unwrap_or_default();
                let escalated = sandbox_permissions.requires_escalated_permissions();
                if sandbox_permissions.uses_additional_permissions() {
                    return Err(FunctionCallError::RespondToModel(
                        "Use use_default or require_escalated for sandbox_permissions.".into(),
                    ));
                }
                if escalated
                    && (args.cmd.is_none()
                        || args.background
                        || args.transcript.is_some()
                        || !args
                            .justification
                            .as_deref()
                            .is_some_and(|reason| !reason.trim().is_empty()))
                {
                    return Err(FunctionCallError::RespondToModel(
                        "Escalation requires a foreground cmd, a non-empty justification, and no transcript.".into(),
                    ));
                }
                if !escalated && args.justification.is_some() {
                    return Err(FunctionCallError::RespondToModel(
                        "Use justification only with require_escalated.".into(),
                    ));
                }
                let cmd = match (args.cmd, args.context, args.session_id) {
                    (None, Some(edit), None)
                        if !args.background
                            && args.transcript.is_none()
                            && args.workdir.is_none()
                            && args.environment_id.is_none()
                            && args.timeout_ms.is_none()
                            && args.max_output_tokens.is_none() =>
                    {
                        return Ok(FreehandCommand::Context(edit));
                    }
                    (None, None, Some(session_id))
                        if !args.background
                            && args.transcript.is_none()
                            && args.workdir.is_none()
                            && args.environment_id.is_none()
                            && args.timeout_ms.is_none() =>
                    {
                        return Ok(FreehandCommand::Poll {
                            session_id,
                            max_output_tokens: args.max_output_tokens,
                        });
                    }
                    (Some(cmd), None, None)
                        if !args.background || args.timeout_ms.is_none() && args.transcript.is_none() => cmd,
                    _ => return Err(FunctionCallError::RespondToModel(
                        "Supply one of cmd, session_id or context. timeout_ms and transcript apply to foreground commands.".into(),
                    )),
                };
                Ok(FreehandCommand::Run {
                    arguments: json!({
                        "cmd": cmd,
                        "sandbox_permissions": sandbox_permissions,
                        "justification": args.justification,
                        "workdir": args.workdir,
                        "environment_id": args.environment_id,
                        "timeout_ms": args.timeout_ms,
                        "max_output_tokens": args.max_output_tokens,
                        "login": false,
                        "yield_time_ms": 1000,
                    })
                    .to_string(),
                    background: args.background,
                    transcript: args.transcript,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freehand_bash_passes_through_only_explicit_timeouts() {
        for (command, expected) in [
            (r#"{"cmd":"true"}"#, None),
            (r#"{"cmd":"true","timeout_ms":500}"#, Some(500)),
        ] {
            let Ok(FreehandCommand::Run { arguments, .. }) = ExecCommandMode::Bash.parse(command)
            else {
                panic!("expected a command");
            };
            let args: super::super::ExecCommandArgs =
                serde_json::from_str(&arguments).expect("command arguments");
            assert_eq!(args.timeout_ms, expected);
        }
    }

    #[test]
    fn freehand_bash_keeps_background_polls_separate_from_commands() {
        assert!(matches!(
            ExecCommandMode::Bash.parse(r#"{"cmd":"sleep 1","background":true}"#),
            Ok(FreehandCommand::Run {
                background: true,
                ..
            })
        ));
        assert!(matches!(
            ExecCommandMode::Bash.parse(r#"{"session_id":1000}"#),
            Ok(FreehandCommand::Poll {
                session_id: 1000,
                ..
            })
        ));
        assert!(
            ExecCommandMode::Bash
                .parse(r#"{"cmd":"true","session_id":1000}"#)
                .is_err()
        );
        assert!(
            ExecCommandMode::Bash
                .parse(r#"{"cmd":"true","sandbox_permissions":"require_escalated"}"#)
                .is_err()
        );
    }

    #[test]
    fn freehand_bash_escalation_requires_a_foreground_command_and_justification() {
        let Ok(FreehandCommand::Run { arguments, .. }) = ExecCommandMode::Bash.parse(
            r#"{"cmd":"true","sandbox_permissions":"require_escalated","justification":"Test escalation"}"#,
        ) else {
            panic!("expected a command");
        };
        let arguments: serde_json::Value =
            serde_json::from_str(&arguments).expect("command arguments");
        assert_eq!(arguments["sandbox_permissions"], "require_escalated");
        assert_eq!(arguments["justification"], "Test escalation");
        for arguments in [
            r#"{"cmd":"true","sandbox_permissions":"require_escalated","justification":" "}"#,
            r#"{"cmd":"true","sandbox_permissions":"require_escalated","justification":"test","background":true}"#,
            r#"{"cmd":"true","sandbox_permissions":"require_escalated","justification":"test","transcript":"transcript.json"}"#,
            r#"{"session_id":1000,"sandbox_permissions":"require_escalated","justification":"test"}"#,
            r#"{"context":{"export":"transcript.json"},"sandbox_permissions":"require_escalated","justification":"test"}"#,
        ] {
            assert!(
                ExecCommandMode::Bash.parse(arguments).is_err(),
                "{arguments}"
            );
        }
    }
}
