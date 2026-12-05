//! Prompts (chapter 05; stage 12): the framing helpers shared with the engine, and rendering a
//! `Prompt` value into the messages a model request sends.

pub mod fit;
pub mod framing;
pub mod render;

pub use render::{
    MAX_RENDERED_BYTES, Message, Part, Plain, RenderError, Rendered, Role, render_plain,
    render_prompt,
};

#[cfg(test)]
mod include_tests;
