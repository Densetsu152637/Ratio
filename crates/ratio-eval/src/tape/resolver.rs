//! Host decisions for calls reached while resuming a tape.

use crate::frame::FrameCtx;
use crate::host::{
    ApprovalRequest, ChatRequest, ConvId, EffectKey, HostError, ModelRequest, ModelResponse,
    Operation, ToolInvocation, ToolOutcome,
};
use crate::value::Value;

/// Consults the host's journal and current rules during resume.
///
/// Each method defaults to an unresolved decision. Resolver implementations may attest to
/// committed journal answers or authorize a fresh attempt. Ratio delivers decisions at the
/// replay barrier. This interface does not itself issue or retry calls.
pub trait Resolver: Send + Sync {
    /// Resolves an interrupted tool invocation.
    fn tool(
        &self,
        _frame: &FrameCtx,
        _key: &EffectKey,
        _call: &ToolInvocation,
    ) -> Resolution<ToolOutcome> {
        Resolution::Unknown
    }

    /// Resolves an interrupted model generation.
    fn generate(
        &self,
        _frame: &FrameCtx,
        _key: &EffectKey,
        _req: &ModelRequest,
    ) -> Resolution<ModelResponse> {
        Resolution::Unknown
    }

    /// Resolves an interrupted chat on a conversation that the host may already have updated.
    fn chat(
        &self,
        _frame: &FrameCtx,
        _key: &EffectKey,
        _conv: ConvId,
        _req: &ChatRequest,
    ) -> Resolution<ModelResponse> {
        Resolution::Unknown
    }

    /// Resolves an interrupted engine operation.
    ///
    /// A host using delegation reconciliation can return the matched committed result with
    /// its labels intact. Missing, conflicting or unverifiable journal evidence is unknown.
    fn operation(&self, _frame: &FrameCtx, _key: &EffectKey, _op: &Operation) -> Resolution<Value> {
        Resolution::Unknown
    }

    /// Checks whether a recorded approval or declassification answer still applies.
    ///
    /// Honour the answer only if the host journal holds the same decision under the same
    /// key and request digest, and the session's rules have not narrowed. The digest `q`
    /// is rebuilt by Ratio. For declassification it binds the value even though the approval
    /// request does not contain it.
    fn approval(
        &self,
        _frame: &FrameCtx,
        _key: &EffectKey,
        _req: &ApprovalRequest,
        _q: &str,
        _recorded: bool,
    ) -> ApprovalResolution {
        ApprovalResolution::AskLive
    }
}

/// The host's decision about an interrupted call.
#[derive(Clone, Debug, Default)]
pub enum Resolution<T> {
    /// The host knows how the call ended and supplies its original result.
    Answer(Result<T, HostError>),
    /// The host authorizes issuing the call again.
    Reissue,
    /// The outcome is uncertain. Ratio applies the default for the call's class.
    #[default]
    Unknown,
}

/// A host journal answer for an interrupted call, before conversion to a program result.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum InterruptedAnswer {
    /// The result of a tool invocation.
    Tool(Result<ToolOutcome, HostError>),
    /// The result of a generation or chat request.
    Model(Result<ModelResponse, HostError>),
    /// The result of an engine operation.
    Operation(Result<Value, HostError>),
}

/// Whether a recorded approval answer can be reused during resume.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ApprovalResolution {
    /// Accept the recorded answer without prompting the user again.
    Honour,
    /// Ask live under current rules. A different answer diverges from the prefix.
    #[default]
    AskLive,
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::frame::{FrameKind, FrameOrigin, Ledgers, Scope, Settings};
    use crate::host::{ApprovalKind, Labelled, ModelRef, OpFamily};

    struct NoJournal;

    impl Resolver for NoJournal {}

    fn turn() -> (FrameCtx, EffectKey) {
        let scope = Scope::session();
        let (ledgers, node) = Ledgers::new(scope.budget, scope.width);
        let key = EffectKey {
            frame: Arc::from("turn"),
            branch: Arc::from(""),
            site: ([7; 32], 1),
            occurrence: 0,
        };
        let frame = FrameCtx {
            path: Arc::clone(&key.frame),
            parent: None,
            kind: FrameKind::Entry,
            harness: Arc::from("main"),
            scope: Arc::new(scope),
            ledgers,
            node,
            settings: Arc::new(Settings::default()),
            origin: FrameOrigin::Session,
            main_system: None,
        };
        (frame, key)
    }

    #[test]
    fn default_resolver_leaves_all_call_outcomes_unknown() {
        let (frame, key) = turn();
        let resolver: &dyn Resolver = &NoJournal;
        let tool = ToolInvocation {
            tool: Arc::from("read_file"),
            builtin: Arc::from("tools.read"),
            args: Vec::new(),
            secret: false,
            in_defer: false,
        };
        let generate = ModelRequest {
            builtin: Arc::from("model.generate"),
            model: ModelRef(Arc::from("test")),
            rendered: Arc::default(),
            max_tokens: None,
            options: Vec::new(),
            schema: None,
            require_schema: false,
            attempt: 0,
            temperature: None,
            logprobs: false,
            raw: false,
            secret: false,
            thinking_cap: None,
            loop_watch: None,
        };
        let chat = ChatRequest {
            builtin: Arc::from("model.chat"),
            model: None,
            max_tokens: None,
            options: Vec::new(),
            instructions: None,
            schema: None,
            require_schema: false,
            attempt: 0,
            secret: false,
            tools: None,
            thinking_cap: None,
            loop_watch: None,
            ratio_tools: Vec::new(),
        };
        let operation = Operation {
            family: OpFamily::Agents,
            builtin: Arc::from("agents.spawn"),
            args: Vec::new(),
            rendered: Vec::new(),
            secret: false,
        };
        assert!(matches!(
            resolver.tool(&frame, &key, &tool),
            Resolution::Unknown
        ));
        assert!(matches!(
            resolver.generate(&frame, &key, &generate),
            Resolution::Unknown
        ));
        assert!(matches!(
            resolver.chat(&frame, &key, ConvId(1), &chat),
            Resolution::Unknown
        ));
        assert!(matches!(
            resolver.operation(&frame, &key, &operation),
            Resolution::Unknown
        ));
    }

    #[test]
    fn default_resolver_asks_live_for_both_kinds_of_approval() {
        let (frame, key) = turn();
        for kind in [ApprovalKind::Request, ApprovalKind::Declassify] {
            let request = ApprovalRequest {
                kind,
                summary: Labelled::plain("review".into()),
                detail: None,
            };
            for recorded in [false, true] {
                assert_eq!(
                    NoJournal.approval(&frame, &key, &request, "rebuilt-digest", recorded),
                    ApprovalResolution::AskLive
                );
            }
        }
    }
}
