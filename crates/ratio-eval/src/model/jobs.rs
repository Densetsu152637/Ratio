//! What each model-asking built-in asks, and what it makes of the replies.

mod checks;
mod choice;
mod generate;
mod judge;
mod many;
mod rank;
mod rated;
mod reason;
mod refinement;
mod reply_json;
mod request;
mod simple;
mod summarize;
mod table;
mod watched;

pub(crate) use rated::{rated_job, usage_value};
pub(crate) use reply_json::{json_int, json_num, json_str};
pub(crate) use summarize::fit_summary_job;
pub(crate) use table::job_for;
