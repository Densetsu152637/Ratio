//! Scripted image dispatch evidence and token accounting.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::frame::FrameCtx;
use crate::host::{Host, HostError, HostFuture, Labelled, ModelRef, ModelRequest, TokenCount};
use crate::prompt::{Part, Rendered};

use super::{Polls, ScriptedHost, State, lock};

/// One part of an image-bearing scripted request, without encoded image data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageCallPart {
    /// Unlabelled text sent beside the images.
    Text(String),
    /// Image identity and pixel dimensions.
    Image {
        /// The encoded image's media type.
        mime: String,
        /// Width in pixels.
        width: u32,
        /// Height in pixels.
        height: u32,
        /// Lower-case SHA-256 digest of the encoded bytes.
        sha256: String,
    },
    /// A part whose labels prohibit recording its contents.
    Redacted,
}

/// An image-bearing scripted model call with its parts in dispatch order.
#[derive(Clone, Debug)]
pub struct ImageModelCall {
    /// The Ratio built-in that made the call.
    pub builtin: Arc<str>,
    /// The selected model.
    pub model: ModelRef,
    /// The system parts, then each message's parts in order.
    pub parts: Vec<ImageCallPart>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ModelMedia {
    Text,
    Images,
}

impl ModelMedia {
    pub(super) fn input_tokens(self, rendered: &Rendered) -> u64 {
        match self {
            Self::Text => 0,
            Self::Images => scripted_input_tokens(rendered),
        }
    }
}

impl ScriptedHost {
    /// Opts into image dispatch and the mock image tokenizer for this host.
    ///
    /// Image dispatch and token accounting require a registered model.
    /// The synthetic tokenizer charges eight tokens per image and one token per four text
    /// bytes, rounded up for the full prompt.
    pub fn enable_images(&self) -> &Self {
        self.images.store(true, Ordering::SeqCst);
        self
    }

    /// The image-bearing model calls received, without encoded image data.
    #[must_use]
    pub fn image_model_calls(&self) -> Vec<ImageModelCall> {
        lock(&self.st).image_model_calls.clone()
    }

    pub(super) fn check_media(&self, media: ModelMedia, has_images: bool) -> Result<(), HostError> {
        match (media, has_images) {
            (ModelMedia::Text, false) => Ok(()),
            (ModelMedia::Images, true) if self.images.load(Ordering::SeqCst) => Ok(()),
            (ModelMedia::Text, true) => Err(HostError::unsupported(
                "image inputs require image dispatch",
            )),
            (ModelMedia::Images, true) => {
                Err(HostError::unsupported("scripted images are disabled"))
            }
            (ModelMedia::Images, false) => {
                Err(HostError::unsupported("expected a rendered image prompt"))
            }
        }
    }

    pub(super) fn check_model_media(
        &self,
        media: ModelMedia,
        has_images: bool,
        frame: &FrameCtx,
        model: &ModelRef,
    ) -> Result<(), HostError> {
        self.check_media(media, has_images)?;
        if media == ModelMedia::Images {
            self.resolve_model(frame, model)?;
        }
        Ok(())
    }

    pub(super) fn scripted_count(
        &self,
        count: TokenCount,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        let polls = self.polls();
        let fail = self.count_fails.load(Ordering::SeqCst);
        Box::pin(async move {
            Polls(polls).await;
            if fail {
                return Err(HostError::ModelFailed {
                    message: Labelled::plain("the tokenizer failed".to_owned()),
                });
            }
            Ok(count)
        })
    }
}

impl State {
    pub(super) fn record_model_call(&mut self, req: ModelRequest, media: ModelMedia) {
        match media {
            ModelMedia::Text => self.model_calls.push(req),
            ModelMedia::Images => self.image_model_calls.push(ImageModelCall {
                builtin: req.builtin,
                model: req.model,
                parts: parts(&req.rendered).map(ImageCallPart::from).collect(),
            }),
        }
    }
}

impl From<&Part> for ImageCallPart {
    fn from(part: &Part) -> Self {
        if !part.labels.is_empty() {
            return Self::Redacted;
        }
        match &part.image {
            Some(image) => Self::Image {
                mime: image.mime().to_owned(),
                width: image.width(),
                height: image.height(),
                sha256: image.sha256().to_owned(),
            },
            None => Self::Text(part.text.clone()),
        }
    }
}

fn parts(rendered: &Rendered) -> impl Iterator<Item = &Part> {
    rendered
        .system
        .iter()
        .chain(rendered.messages.iter().flat_map(|message| &message.parts))
}

pub(super) fn scripted_input_tokens(rendered: &Rendered) -> u64 {
    const TOKENS_PER_IMAGE: u64 = 8;
    let image_count = parts(rendered).filter(|part| part.image.is_some()).count() as u64;
    (rendered.len() as u64).div_ceil(4) + TOKENS_PER_IMAGE * image_count
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;

    use super::*;
    use crate::driver::block_on;
    use crate::frame::{Card, Location, Scope, stack::FrameStack};
    use crate::heap::Heap;
    use crate::host::{
        ChatRequest, ConvId, CountMethod, Countable, EffectCtx, EffectKey, ModelCard, StreamItem,
    };
    use crate::labels::Labels;
    use crate::machine::CancelToken;
    use crate::prompt::{Message, Role};
    use crate::value::Value;

    fn image_prompt() -> Rendered {
        // No decoder is involved in this fixture. The host supplies a typed image.
        let bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        let value = Value::image(&Heap::unmetered(), "image/png", 2, 1, bytes).unwrap();
        let image = value.as_image().unwrap().clone();
        Rendered {
            system: Vec::new(),
            messages: vec![Message {
                role: Role::User,
                parts: vec![
                    Part {
                        section: "data",
                        text: "first".to_owned(),
                        trusted: false,
                        labels: Labels::source(0),
                        image: None,
                    },
                    Part {
                        section: "image",
                        text: String::new(),
                        trusted: false,
                        labels: Labels::NONE,
                        image: Some(image),
                    },
                ],
            }],
        }
    }

    #[test]
    fn image_counts_are_opt_in_and_exact() {
        let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
        let frame = FrameStack::new(&host.session(), 100).top().ctx.clone();
        let model = ModelRef(Arc::from("fixture"));
        host.card(ModelCard {
            name: Arc::clone(&model.0),
            location: Location::Local,
            card: Card::default(),
        });
        let unknown = ModelRef(Arc::from("unknown"));
        let what = Countable::Rendered(Arc::new(image_prompt()));
        let count = || {
            block_on(Arc::clone(&host).count_image_tokens(
                frame.clone(),
                None,
                model.clone(),
                what.clone(),
            ))
        };
        assert!(!host.supports_images(&frame, &model));
        assert!(matches!(count(), Err(HostError::Unsupported { .. })));
        host.enable_images();
        assert!(host.supports_images(&frame, &model));
        assert!(!host.supports_images(&frame, &unknown));
        assert!(matches!(
            block_on(Arc::clone(&host).count_image_tokens(
                frame.clone(),
                None,
                unknown,
                what.clone(),
            )),
            Err(HostError::NotFound { .. })
        ));
        assert_eq!(host.count_calls(), 0);
        let result = count().unwrap();
        assert_eq!(result.method, CountMethod::Exact);
        assert_eq!(result.tokens, 10);
        assert_eq!(host.count_calls(), 1);
        assert!(host.counts().is_empty());
        assert!(matches!(
            block_on(Arc::clone(&host).count_tokens(frame, None, model, what)),
            Err(HostError::Unsupported { .. })
        ));
    }

    #[test]
    fn unknown_image_models_leave_scripts_untouched() {
        let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
        host.enable_images()
            .reply("reply", Labels::NONE)
            .stream_reply(&["stream"], None);
        let frame = FrameStack::new(&host.session(), 100).top().ctx.clone();
        let rendered = Arc::new(image_prompt());
        let model = ModelRef(Arc::from("unknown"));
        let effect = |occurrence| EffectCtx {
            key: EffectKey {
                frame: Arc::clone(&frame.path),
                branch: Arc::from(""),
                site: ([0; 32], 0),
                occurrence,
            },
            cancel: CancelToken::new(),
            deadline: None,
            compactor: crate::host::CompactorMeter::default(),
        };
        let request = |builtin| ModelRequest {
            builtin: Arc::from(builtin),
            model: model.clone(),
            rendered: Arc::clone(&rendered),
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
        assert!(matches!(
            block_on(Arc::clone(&host).generate_images(
                frame.clone(),
                effect(0),
                request("model.generate"),
            )),
            Err(HostError::NotFound { .. })
        ));
        let mut stream =
            Arc::clone(&host).stream_images(frame.clone(), effect(1), request("model.stream"));
        assert!(matches!(
            block_on(poll_fn(|cx| stream.poll_next(cx))),
            StreamItem::Failed(HostError::NotFound { .. }, None)
        ));
        let chat = ChatRequest {
            builtin: Arc::from("model.chat_as"),
            model: Some(model),
            max_tokens: None,
            options: Vec::new(),
            instructions: Some(rendered),
            schema: None,
            require_schema: false,
            attempt: 0,
            secret: false,
            tools: None,
            thinking_cap: None,
            loop_watch: None,
            ratio_tools: Vec::new(),
        };
        let chat_effect = effect(2);
        assert!(matches!(
            block_on(Arc::clone(&host).chat_images(frame, chat_effect, ConvId(1), chat)),
            Err(HostError::NotFound { .. })
        ));
        assert!(host.image_model_calls().is_empty());
        let state = lock(&host.st);
        assert_eq!(state.replies.len(), 1);
        assert_eq!(state.streams.len(), 1);
    }

    #[test]
    fn image_evidence_keeps_part_order_and_redacts_labelled_text() {
        let prompt = image_prompt();
        let observed: Vec<_> = parts(&prompt).map(ImageCallPart::from).collect();
        assert!(matches!(
            observed.as_slice(),
            [
                ImageCallPart::Redacted,
                ImageCallPart::Image {
                    mime,
                    width: 2,
                    height: 1,
                    sha256
                },
            ] if mime == "image/png" && sha256.len() == 64
        ));
    }
}
