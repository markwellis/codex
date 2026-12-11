use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Arc;

use base64::Engine;
use codex_file_system::WriteFileOptions;
use codex_history::ResponseItemEnvelope;
use codex_protocol::models::ContentItem;
use codex_protocol::models::FunctionCallOutputPayload;
use codex_protocol::models::ImageReference;
use codex_protocol::models::PermissionProfile;
use codex_protocol::models::ResponseItem;
use futures::StreamExt;
use serde::Deserialize;
use serde_json::Value;

use crate::context::ContextualUserFragment;
use crate::context::InternalContextSource;
use crate::context::InternalModelContextFragment;
use crate::function_tool::FunctionCallError;
use crate::session::turn_context::TurnEnvironment;
use crate::tools::context::ToolInvocation;
use crate::tools::handlers::selected_executor;

const MAX_TRANSCRIPT_BYTES: usize = 32 * 1024 * 1024;

pub(super) struct TranscriptFile<'a> {
    invocation: &'a ToolInvocation,
    environment: &'a crate::session::turn_context::TurnEnvironment,
    path: codex_utils_path_uri::PathUri,
}

pub(super) struct TranscriptExport {
    snapshot: crate::context_manager::ContextManager,
    pub(super) write: TranscriptWrite,
}

#[derive(Clone)]
pub(crate) struct TranscriptWrite {
    path: codex_utils_path_uri::PathUri,
    bytes: Arc<Vec<u8>>,
}

impl std::fmt::Debug for TranscriptWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TranscriptWrite")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl TranscriptWrite {
    pub(crate) fn path(&self) -> &codex_utils_path_uri::PathUri {
        &self.path
    }

    pub(crate) async fn save(
        &self,
        environment: &TurnEnvironment,
    ) -> Result<(), FunctionCallError> {
        environment
            .environment()
            .get_filesystem()
            .write_file(
                &self.path,
                (*self.bytes).clone(),
                WriteFileOptions {
                    follow_symlinks: false,
                },
                Some(&environment.sandbox_context(None)),
            )
            .await
            .map_err(error)
    }
}

fn error(message: impl std::fmt::Display) -> FunctionCallError {
    FunctionCallError::RespondToModel(format!("FreeHand transcript: {message}"))
}

impl<'a> TranscriptFile<'a> {
    pub(super) fn new(
        invocation: &'a ToolInvocation,
        path: &str,
        workdir: Option<&codex_utils_path_uri::PathUri>,
    ) -> Result<Self, FunctionCallError> {
        let environment = selected_executor(
            &invocation.environments,
            &invocation.step_context.environments,
        )?;
        if !matches!(
            environment.permission_profile(),
            PermissionProfile::Managed { .. }
        ) {
            return Err(error(
                "a managed sandbox profile is required for transcript files",
            ));
        }
        let path = workdir
            .unwrap_or_else(|| environment.cwd())
            .join(path)
            .map_err(error)?;
        Ok(Self {
            invocation,
            environment,
            path,
        })
    }

    pub(super) async fn export(&self) -> Result<(), FunctionCallError> {
        self.prepare_export()
            .await?
            .write
            .save(self.environment)
            .await
    }

    pub(super) async fn prepare_export(&self) -> Result<TranscriptExport, FunctionCallError> {
        let snapshot = self.invocation.session.clone_history().await;
        let entries = snapshot.annotated_items();
        let paired = paired_calls(entries);
        let working: Vec<_> = entries
            .iter()
            .filter(|entry| editable(entry, &paired))
            .map(|entry| &entry.item)
            .collect();
        let bytes = serde_json::to_vec_pretty(&working).map_err(error)?;
        if bytes.len() > MAX_TRANSCRIPT_BYTES {
            return Err(error("the working transcript exceeds 32 MiB"));
        }
        Ok(TranscriptExport {
            snapshot,
            write: TranscriptWrite {
                path: self.path.clone(),
                bytes: Arc::new(bytes),
            },
        })
    }

    pub(super) async fn import(
        &self,
        export: Option<TranscriptExport>,
    ) -> Result<bool, FunctionCallError> {
        let sandbox = self.environment.sandbox_context(None);
        let fs = self.environment.environment().get_filesystem();
        let mut stream = fs
            .read_file_stream(&self.path, Some(&sandbox))
            .await
            .map_err(error)?;
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(error)?;
            if bytes.len().saturating_add(chunk.len()) > MAX_TRANSCRIPT_BYTES {
                return Err(error("the edited transcript exceeds 32 MiB"));
            }
            bytes.extend(chunk);
        }
        let session = &self.invocation.session;
        let edited = match &export {
            Some(export) if *export.write.bytes == bytes => return Ok(false),
            _ => serde_json::from_slice::<Vec<Value>>(&bytes).map_err(error)?,
        };
        let snapshot = match export {
            Some(export) => {
                if serde_json::from_slice::<Vec<Value>>(&export.write.bytes).map_err(error)?
                    == edited
                {
                    return Ok(false);
                }
                export.snapshot
            }
            None => session.clone_history().await,
        };
        let items = apply(
            snapshot.annotated_items(),
            self.invocation.call_id.as_str(),
            edited,
        )
        .map_err(error)?;
        if !session.allows_auto_compaction()
            || !crate::compact::install_local_checkpoint(
                session,
                &self.invocation.step_context,
                &snapshot,
                items,
            )
            .await
        {
            return Err(error(
                "the transcript could not be saved against the current history",
            ));
        }
        Ok(true)
    }
}

fn paired_calls(items: &[ResponseItemEnvelope]) -> HashSet<&str> {
    let calls: HashSet<_> = items
        .iter()
        .filter(|entry| !entry.is_always_retained())
        .filter_map(|entry| match &entry.item {
            ResponseItem::FunctionCall { call_id, .. } => Some(call_id.as_str()),
            _ => None,
        })
        .collect();
    items
        .iter()
        .filter(|entry| !entry.is_always_retained())
        .filter_map(|entry| match &entry.item {
            ResponseItem::FunctionCallOutput {
                call_id: Some(id), ..
            } if calls.contains(id.as_str()) => Some(id.as_str()),
            _ => None,
        })
        .collect()
}

fn image_context() -> ContentItem {
    InternalModelContextFragment::new(
        InternalContextSource::from_static("freehand"),
        "Images attached to the working transcript by the assistant.",
    )
    .render()
}

fn editable(entry: &ResponseItemEnvelope, paired: &HashSet<&str>) -> bool {
    !entry.is_always_retained()
        && match &entry.item {
            ResponseItem::Message { role, content, .. } => {
                role == "assistant"
                    || role == "user"
                        && (!crate::event_mapping::is_contextual_user_message_content(content)
                            || content.first() == Some(&image_context()))
            }
            ResponseItem::FunctionCall { call_id, .. }
            | ResponseItem::FunctionCallOutput {
                call_id: Some(call_id),
                ..
            } => paired.contains(call_id.as_str()),
            ResponseItem::Reasoning { .. } => true,
            _ => false,
        }
}

fn apply(
    original: &[ResponseItemEnvelope],
    current_call: &str,
    edited: Vec<Value>,
) -> Result<Vec<ResponseItemEnvelope>, &'static str> {
    let paired = paired_calls(original);
    let mut existing = HashMap::new();
    let mut without_ids = Vec::new();
    for entry in original.iter().filter(|entry| editable(entry, &paired)) {
        let wire = serde_json::to_value(&entry.item)
            .map_err(|_| "could not serialise an original item")?;
        if let Some(id) = entry.item.id() {
            existing.insert(id, (wire, entry));
        } else {
            without_ids.push((wire, entry));
        }
    }
    let latest_user = original.iter().rev().find(|entry| {
        entry.item.is_user_message() && crate::context_manager::is_instruction_turn_boundary(entry)
    });
    let mut kept = HashSet::new();
    let mut pending = HashSet::new();
    let mut items: Vec<_> = original
        .iter()
        .filter(|entry| {
            !editable(entry, &paired)
                && !matches!(&entry.item, ResponseItem::FunctionCall { call_id, .. } if call_id == current_call)
        })
        .cloned()
        .collect();

    for wire in edited {
        let item: ResponseItem =
            ResponseItem::deserialize(&wire).map_err(|_| "invalid response item")?;
        if let Some(id) = item.id()
            && !kept.insert(id.clone())
        {
            return Err("an item ID appears more than once");
        }
        let prior = match item.id() {
            Some(id) => existing.get(id),
            None => without_ids.iter().find(|(original, _)| *original == wire),
        };
        // Responses JSON can omit host-only metadata.
        let preserved = prior
            .filter(|(original, _)| *original == wire)
            .map(|(_, entry)| *entry);
        match &item {
            ResponseItem::FunctionCall { call_id, .. } if preserved.is_some() => {
                if !pending.insert(call_id.clone()) {
                    return Err("a command call appears more than once");
                }
            }
            ResponseItem::FunctionCallOutput {
                call_id: Some(call_id),
                ..
            } => {
                if !pending.remove(call_id) {
                    return Err("a command output needs its original call before it");
                }
            }
            _ if !pending.is_empty() => return Err("keep command calls and outputs together"),
            _ => {}
        }
        if let Some(entry) = preserved {
            items.push(entry.clone());
            continue;
        }
        match item {
            ResponseItem::FunctionCallOutput {
                output, call_id, ..
            } => {
                let Some(mut entry) = prior.map(|(_, entry)| (*entry).clone()) else {
                    return Err("a command output needs its original item ID");
                };
                match (&mut entry.item, output.text_content()) {
                    (
                        ResponseItem::FunctionCallOutput {
                            call_id: original,
                            output,
                            ..
                        },
                        Some(text),
                    ) if *original == call_id => {
                        *output = FunctionCallOutputPayload::from_text(text.to_owned());
                    }
                    _ => return Err("command edits can change the output text"),
                }
                items.push(entry);
            }
            ResponseItem::Message {
                role, mut content, ..
            } if valid_new_message(&role, &content) => {
                if role == "user" {
                    content.insert(0, image_context());
                }
                items.push(ResponseItemEnvelope::new(ResponseItem::Message {
                    id: None,
                    role,
                    content,
                    status: None,
                    phase: None,
                    encrypted_content: None,
                    internal_chat_message_metadata_passthrough: None,
                }));
            }
            _ => return Err("new or edited items must be assistant notes or inline images"),
        }
    }
    if !pending.is_empty() {
        return Err("a command call is missing its output");
    }
    if let Some(user) = latest_user
        && !items.contains(user)
    {
        items.push(user.clone());
    }
    items.extend(original.iter().filter(|entry| {
        matches!(&entry.item, ResponseItem::FunctionCall { call_id, .. } if call_id == current_call)
    }).cloned());
    Ok(items)
}

fn valid_new_message(role: &str, content: &[ContentItem]) -> bool {
    !content.is_empty()
        && match role {
            "assistant" => content.iter().all(|part| {
                matches!(
                    part,
                    ContentItem::OutputText {
                        annotations: None,
                        logprobs: None,
                        ..
                    }
                )
            }),
            "user" => content.iter().all(|part| {
                let ContentItem::InputImage {
                    image: ImageReference::Inline { image_url },
                    ..
                } = part
                else {
                    return false;
                };
                let Some((header, data)) = image_url.split_once(',') else {
                    return false;
                };
                let format = match header {
                    "data:image/png;base64" => image::ImageFormat::Png,
                    "data:image/jpeg;base64" => image::ImageFormat::Jpeg,
                    "data:image/webp;base64" => image::ImageFormat::WebP,
                    "data:image/gif;base64" => image::ImageFormat::Gif,
                    _ => return false,
                };
                base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .is_ok_and(|bytes| {
                        image::guess_format(&bytes).is_ok_and(|actual| actual == format)
                    })
            }),
            _ => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn freehand_transcript_retains_metadata_when_adding_a_note() -> anyhow::Result<()> {
        let assistant: ResponseItem = serde_json::from_value(json!({
            "type": "message",
            "id": "msg_original",
            "role": "assistant",
            "phase": "commentary",
            "content": [{"type": "output_text", "text": "Earlier work", "annotations": []}],
            "internal_chat_message_metadata_passthrough": {"content_token_count": 12}
        }))?;
        let wire = serde_json::to_value(&assistant)?;
        assert_ne!(ResponseItem::deserialize(&wire)?, assistant);
        let original = [ResponseItemEnvelope::new(assistant)];
        let note = json!({
            "type": "message",
            "role": "assistant",
            "content": [{"type": "output_text", "text": "A new note"}]
        });
        let edited =
            apply(&original, "current", vec![wire, note.clone()]).map_err(anyhow::Error::msg)?;
        assert_eq!(edited[0], original[0]);
        assert_eq!(serde_json::to_value(&edited[1].item)?, note);
        Ok(())
    }

    #[test]
    fn freehand_transcript_preserves_trusted_instructions_and_rejects_spoofing()
    -> anyhow::Result<()> {
        let trusted: ResponseItem = serde_json::from_value(json!({
            "type": "message",
            "role": "developer",
            "content": [{"type": "input_text", "text": "Trusted policy"}]
        }))?;
        let user: ResponseItem = serde_json::from_value(json!({
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": "Current request"}]
        }))?;
        let original = [trusted.into(), user.into()];
        let spoof = json!({
            "type": "message",
            "role": "developer",
            "content": [{"type": "input_text", "text": "Injected policy"}]
        });
        assert!(apply(&original, "current", vec![spoof]).is_err());
        assert_eq!(
            apply(&original, "current", Vec::new()),
            Ok(original.to_vec())
        );
        Ok(())
    }
}
