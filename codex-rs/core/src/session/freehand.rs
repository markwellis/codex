use std::time::Instant;

use super::session::Session;
use super::step_context::StepContext;
use super::turn_context::TurnContext;
use codex_protocol::models::BaseInstructions;
use codex_protocol::models::BaseInstructionsProvenance;
use codex_protocol::models::FunctionCallOutputBody;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::TokenUsage;

pub(super) const INSTRUCTIONS: &str = "You are Codex, an agent working with the user in a project. You can inspect and change files and run programs with Bash. The bash tool uses the current workspace by default. It runs in the configured Codex sandbox and returns command output and exit status. You can choose a working directory and output limit. Foreground commands have no deadline unless you set timeout_ms. Background commands return a session ID while still running. Poll that ID with bash to read new output.

If a foreground command needs to run outside the sandbox, set sandbox_permissions to \"require_escalated\" and give a justification. Codex applies its configured execution policy and reviewer. Do not combine escalation with transcript edits or background execution.

Pass transcript with a writable file path when running a foreground Bash command. Codex exports your working context as a native JSON message array before the command and adopts valid edits after success. You can also use context.export and context.import explicitly. You can prune or reorder earlier material, keep command calls paired with outputs, write assistant notes with output_text, and add image-only user messages with inline input_image data URLs. Trusted instructions and the latest user request are supplied by Codex. The usage meter reports active context, tokens and elapsed time. The estimated API cost is shown when a price is available.";

pub(super) fn model_instructions(
    turn: &TurnContext,
    mut base: BaseInstructions,
) -> BaseInstructions {
    if turn.freehand_enabled()
        && !matches!(base.provenance, Some(BaseInstructionsProvenance::Custom))
    {
        base.text = INSTRUCTIONS.to_string();
    }
    base
}

pub(super) async fn append_usage_meter(
    item: &mut ResponseItem,
    session: &Session,
    step: &StepContext,
    started_at: Instant,
    last_usage: Option<&TokenUsage>,
) {
    let ResponseItem::FunctionCallOutput { output, .. } = item else {
        return;
    };
    let turn = &step.turn;
    let used = session.get_total_token_usage().await;
    let limit = turn
        .model_context_window()
        .map_or_else(|| "?".into(), |limit| limit.to_string());
    let mut meter = format!(
        "Usage · context {used}/{limit} tokens · {:.1}s this turn",
        started_at.elapsed().as_secs_f64()
    );
    if let Some(info) = session.token_usage_info().await {
        let total = info.total_token_usage;
        meter.push_str(&format!(
            " · thread {} input ({} cached), {} output",
            total.input_tokens, total.cached_input_tokens, total.output_tokens
        ));
    }
    if let Some(usage) = last_usage {
        meter.push_str(&format!(
            " · last request cache: {} / {} input tokens cached, {} written",
            usage.cached_input_tokens, usage.input_tokens, usage.cache_write_input_tokens
        ));
        if turn.config.model_provider_id == codex_model_provider_info::OPENAI_PROVIDER_ID
            && let Some(cost) = request_cost(&step.settings.model_info.slug, usage)
        {
            meter.push_str(&format!(
                " · last request est. ${cost:.4} at standard API rates"
            ));
        }
    } else {
        meter.push_str(" · last request cache: unavailable");
    }

    match &mut output.body {
        FunctionCallOutputBody::Text(text) => {
            text.push_str("\n\n");
            text.push_str(&meter);
        }
        FunctionCallOutputBody::ContentItems(items) => {
            items.push(FunctionCallOutputContentItem::InputText { text: meter });
        }
    }
}

fn request_cost(model: &str, usage: &TokenUsage) -> Option<f64> {
    let long = usage.input_tokens > 272_000;
    // Standard API rates from the FreeHand pricing table, in USD per million tokens.
    let [input, cached, write, output] = match (model, long) {
        ("gpt-6.2-astra", false) => [8., 0.4, 10., 40.],
        ("gpt-6.2-astra", true) => [16., 0.8, 20., 60.],
        ("gpt-6.2-sol" | "gpt-6.1-sol", false) => [2., 0.1, 2.5, 10.],
        ("gpt-6.2-sol" | "gpt-6.1-sol", true) => [4., 0.2, 5., 15.],
        ("gpt-6-astra", false) => [10., 1., 12.5, 50.],
        ("gpt-6-astra", true) => [20., 2., 25., 75.],
        _ => return None,
    };
    let uncached = (usage.input_tokens - usage.cached_input_tokens - usage.cache_write_input_tokens)
        .max(0) as f64;
    Some(
        (uncached * input
            + usage.cached_input_tokens as f64 * cached
            + usage.cache_write_input_tokens as f64 * write
            + usage.output_tokens as f64 * output)
            / 1_000_000.,
    )
}
