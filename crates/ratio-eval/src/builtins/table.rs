//! The table of built-ins: a built-in's index here is its identity in the prepared form.

use super::builtin::Sizer::{Args as A, Re as R};
use super::builtin::{Builtin, Imp, NONE, OFFLOAD, REGEX, REGEX_ITER, SCANS_OFFLOAD};
use super::class::Class;
use super::control::{assert, assert_eq, ensure, fail, fallback, formal_eval, result};
use super::data_ops::{
    json_decode, json_encode, json_get, json_parse, map_get, map_keys, map_set, math_abs, math_max,
    math_min,
};
use super::diff::{s_lines, s_unified, s_words};
use super::list_ops::{
    list_contains, list_filter, list_filter_map, list_first, list_fold, list_get, list_len,
    list_map, list_push, list_sort_by, list_sum, list_take,
};
use super::math::s_list;
use super::sizing::{
    s_first, s_first_third, s_join, s_map_key, s_none, s_product, s_repeat, s_resolve_quotes,
    s_sections, s_three, s_two, s_weight_first, s_weight_two,
};
use super::template::s_template;
use super::text as t;
use super::text_ops::{
    text_contains, text_join, text_len, text_repeat, text_show, text_similarity, text_split_once,
    text_trim, text_upper,
};
use super::url::s_with_query;
use super::vec::{s_top_k, s_vec, s_weight_two_lists};
use super::{
    codec, diff, either, hash, json, list, map, math, maybe, path, prompt, regex, template, time,
    url, vec,
};

// ---- the table ----

macro_rules! table {
    ($($(#[$attr:meta])* $name:literal, $class:ident, $size:expr, $flags:ident, $imp:expr;)*) => {
        /// Every built-in, in table order: a built-in's index is its identity in the prepared form.
        pub(crate) const BUILTINS: &[Builtin] = &[
            $($(#[$attr])* Builtin { name: $name, class: Class::$class, size: $size, flags: $flags, imp: $imp },)*
        ];
    };
}

table! {
    "fail", Const, A(s_none), NONE, Imp::Pure(fail);
    "result", Const, A(s_none), NONE, Imp::Task(result);
    "assert", Const, A(s_none), NONE, Imp::Pure(assert);
    "assert_eq", Linear, A(s_weight_two), NONE, Imp::Pure(assert_eq);
    "ensure", Const, A(s_none), NONE, Imp::Pure(ensure);
    "fallback", Const, A(s_none), NONE, Imp::Task(fallback);
    // ---- stage 11b: the pure half of `time` ----
    // ---- slice F: formal objects (`expr` here; `regex` and solvers arrive with later changes) ----
    "formal.eval", Const, A(s_none), NONE, Imp::Pure(formal_eval);
    "time.add", Const, A(s_none), NONE, Imp::Pure(time::add);
    "time.diff", Const, A(s_none), NONE, Imp::Pure(time::diff);
    "time.format", Linear, A(time::s_format), NONE, Imp::Pure(time::format);
    "time.parse", Linear, A(time::s_parse), NONE, Imp::Pure(time::parse);
    "time.date", Const, A(s_none), NONE, Imp::Pure(time::date);
    "time.duration", Const, A(s_none), NONE, Imp::Pure(time::duration_of);
    "time.seconds", Const, A(s_none), NONE, Imp::Pure(time::seconds);
    "time.show", Const, A(s_none), NONE, Imp::Pure(time::show);
    "list.len", Const, A(s_none), NONE, Imp::Pure(list_len);
    "list.get", Log, A(s_first), NONE, Imp::Pure(list_get);
    "list.first", Const, A(s_none), NONE, Imp::Pure(list_first);
    "list.push", Log, A(s_first), NONE, Imp::Pure(list_push);
    "list.map", Linear, A(s_first), NONE, Imp::Task(list_map);
    "list.filter", Linear, A(s_first), NONE, Imp::Task(list_filter);
    "list.filter_map", Linear, A(s_first), NONE, Imp::Task(list_filter_map);
    "list.fold", Linear, A(s_first), NONE, Imp::Task(list_fold);
    "list.contains", Linear, A(s_weight_two), NONE, Imp::Pure(list_contains);
    "list.sort_by", NLogN, A(s_first), NONE, Imp::Task(list_sort_by);
    "list.take", Log, A(s_first), NONE, Imp::Pure(list_take);
    "list.sum", Linear, A(s_first), NONE, Imp::Pure(list_sum);
    "text.len", Const, A(s_none), NONE, Imp::Pure(text_len);
    "text.is_empty", Const, A(s_none), NONE, Imp::Pure(t::is_empty);
    "text.lower", Linear, A(s_first), OFFLOAD, Imp::Pure(t::lower);
    "text.upper", Linear, A(s_first), OFFLOAD, Imp::Pure(text_upper);
    "text.trim", Linear, A(s_first), OFFLOAD, Imp::Pure(text_trim);
    "text.trim_start", Linear, A(s_first), OFFLOAD, Imp::Pure(t::trim_start);
    "text.trim_end", Linear, A(s_first), OFFLOAD, Imp::Pure(t::trim_end);
    "text.contains", Linear, A(s_two), OFFLOAD, Imp::Pure(text_contains);
    "text.starts_with", Linear, A(s_two), OFFLOAD, Imp::Pure(t::starts_with);
    "text.ends_with", Linear, A(s_two), OFFLOAD, Imp::Pure(t::ends_with);
    "text.find", Linear, A(s_two), OFFLOAD, Imp::Pure(t::find);
    "text.rfind", Linear, A(s_two), OFFLOAD, Imp::Pure(t::rfind);
    "text.count", Linear, A(s_two), OFFLOAD, Imp::Pure(t::count);
    "text.slice", Linear, A(s_first), OFFLOAD, Imp::Pure(t::slice);
    "text.truncate", Linear, A(s_first_third), OFFLOAD, Imp::Pure(t::truncate);
    "text.split", Linear, A(s_two), OFFLOAD, Imp::Pure(t::split);
    "text.split_once", Linear, A(s_two), OFFLOAD, Imp::Pure(text_split_once);
    "text.lines", Linear, A(s_first), OFFLOAD, Imp::Pure(t::lines);
    "text.words", Linear, A(s_first), OFFLOAD, Imp::Pure(t::words);
    "text.chars", Linear, A(s_first), OFFLOAD, Imp::Pure(t::chars);
    "text.join", Linear, A(s_join), OFFLOAD, Imp::Pure(text_join);
    "text.replace", Linear, A(s_three), OFFLOAD, Imp::Pure(t::replace);
    "text.replace_first", Linear, A(s_three), OFFLOAD, Imp::Pure(t::replace_first);
    "text.repeat", Output, A(s_repeat), OFFLOAD, Imp::Pure(text_repeat);
    "text.reverse", Linear, A(s_first), OFFLOAD, Imp::Pure(t::reverse);
    "text.pad_start", Output, A(t::s_pad), OFFLOAD, Imp::Pure(t::pad_start);
    "text.pad_end", Output, A(t::s_pad), OFFLOAD, Imp::Pure(t::pad_end);
    "text.before", Linear, A(s_two), OFFLOAD, Imp::Pure(t::before);
    "text.after", Linear, A(s_two), OFFLOAD, Imp::Pure(t::after);
    "text.before_last", Linear, A(s_two), OFFLOAD, Imp::Pure(t::before_last);
    "text.after_last", Linear, A(s_two), OFFLOAD, Imp::Pure(t::after_last);
    "text.strip_prefix", Linear, A(s_two), OFFLOAD, Imp::Pure(t::strip_prefix);
    "text.strip_suffix", Linear, A(s_two), OFFLOAD, Imp::Pure(t::strip_suffix);
    "text.trim_end_matches", Linear, A(s_two), OFFLOAD, Imp::Pure(t::trim_end_matches);
    "text.dedent", Linear, A(s_first), OFFLOAD, Imp::Pure(t::dedent);
    // ---- slice G1: quoted fields ----
    "text.locate", Linear, A(s_two), OFFLOAD, Imp::Pure(t::locate);
    "model.resolve_quotes", Output, A(s_resolve_quotes), OFFLOAD, Imp::Pure(crate::model::resolve_quotes);
    "text.indent", Linear, A(s_two), OFFLOAD, Imp::Pure(t::indent);
    "text.wrap", Linear, A(s_first), OFFLOAD, Imp::Pure(t::wrap);
    "text.number_lines", Linear, A(s_first), OFFLOAD, Imp::Pure(t::number_lines);
    "text.show", Linear, A(s_weight_first), OFFLOAD, Imp::Pure(text_show);
    "text.parse_int", Linear, A(s_first), OFFLOAD, Imp::Pure(t::parse_int);
    "text.parse_float", Linear, A(s_first), OFFLOAD, Imp::Pure(t::parse_float);
    "text.similarity", Product, A(s_product), OFFLOAD, Imp::Pure(text_similarity);
    "text.extract_json", Linear, A(s_first), OFFLOAD, Imp::Pure(t::extract_json);
    "text.code_blocks", Linear, A(s_two), OFFLOAD, Imp::Pure(t::code_blocks);
    "text.quote", Linear, A(s_two), OFFLOAD, Imp::Pure(t::quote);
    "model.render", Linear, A(s_weight_first), NONE, Imp::Pure(prompt::render);
    "model.prompt_hash", Linear, A(s_weight_first), NONE, Imp::Pure(prompt::prompt_hash);
    "model.route", Const, A(s_none), NONE, Imp::Pure(prompt::route);
    "model.prioritize", Linear, A(s_sections), NONE, Imp::Pure(prompt::prioritize);
    "think.vote", Const, A(s_none), NONE, Imp::Task(crate::model::vote);
    "think.self_consistency", Const, A(s_none), NONE, Imp::Task(crate::model::self_consistency);
    "think.best_of", Const, A(s_none), NONE, Imp::Task(crate::model::best_of);
    "think.debate", Const, A(s_none), NONE, Imp::Task(crate::model::debate);
    "think.refine", Const, A(s_none), NONE, Imp::Task(crate::model::refine);
    "think.until", Const, A(s_none), NONE, Imp::Task(crate::model::until);
    "think.check", Const, A(s_none), NONE, Imp::Task(crate::model::check);
    "model.verify_example", Const, A(s_none), NONE, Imp::Task(crate::model::verify_example);
    "think.tree_search", Const, A(s_none), NONE, Imp::Task(crate::model::tree_search);
    "think.beam_search", Const, A(s_none), NONE, Imp::Task(crate::model::beam_search);
    "think.mcts", Const, A(s_none), NONE, Imp::Task(crate::model::mcts);
    "think.loop_guard", Const, A(s_none), NONE, Imp::Pure(crate::model::loop_guard);
    "think.uncertainty", Linear, A(s_weight_first), NONE, Imp::Pure(crate::model::uncertainty);
    "re.is_match", Product, R(regex::s_is_match), REGEX, Imp::Pure(regex::is_match);
    "re.find", Product, R(regex::s_find), REGEX, Imp::Pure(regex::find);
    "re.find_all", Product, R(regex::s_find), REGEX_ITER, Imp::Pure(regex::find_all);
    "re.captures", Product, R(regex::s_captures), REGEX, Imp::Pure(regex::captures);
    "re.captures_all", Product, R(regex::s_captures), REGEX_ITER, Imp::Pure(regex::captures_all);
    "re.replace", Product, R(regex::s_replace), REGEX, Imp::Pure(regex::replace);
    "re.replace_all", Product, R(regex::s_replace), REGEX_ITER, Imp::Pure(regex::replace_all);
    "re.split", Product, R(regex::s_find), REGEX_ITER, Imp::Pure(regex::split);
    "re.escape", Linear, A(s_first), OFFLOAD, Imp::Pure(regex::escape);
    "map.get", Log, A(s_map_key), NONE, Imp::Pure(map_get);
    "map.set", Log, A(s_map_key), NONE, Imp::Pure(map_set);
    "map.keys", Linear, A(s_first), NONE, Imp::Pure(map_keys);
    "json.parse", Linear, A(s_first), OFFLOAD, Imp::Pure(json_parse);
    "json.decode", Linear, A(s_weight_first), NONE, Imp::Pure(json_decode);
    "json.get", Linear, A(s_two), NONE, Imp::Pure(json_get);
    "json.encode", Linear, A(s_weight_first), NONE, Imp::Pure(json_encode);
    // ---- stage 8 (data II): the rest of json, list and map (chapter 06, data) ----
    "list.is_empty", Const, A(s_none), OFFLOAD, Imp::Pure(list::is_empty);
    "list.last", Const, A(s_none), OFFLOAD, Imp::Pure(list::last);
    "list.insert", Log, A(s_first), OFFLOAD, Imp::Pure(list::insert);
    "list.remove_at", Log, A(s_first), OFFLOAD, Imp::Pure(list::remove_at);
    "list.concat", Log, A(s_two), OFFLOAD, Imp::Pure(list::concat);
    "list.flatten", Linear, A(s_weight_first), OFFLOAD, Imp::Pure(list::flatten);
    "list.range", Output, A(list::s_range), OFFLOAD, Imp::Pure(list::range);
    "list.repeat", Output, A(list::s_repeat), OFFLOAD, Imp::Pure(list::repeat);
    "list.map_indexed", Linear, A(s_first), NONE, Imp::Task(list::map_indexed);
    "list.flat_map", Linear, A(s_first), NONE, Imp::Task(list::flat_map);
    "list.reduce", Linear, A(s_first), NONE, Imp::Task(list::reduce);
    "list.find", Linear, A(s_first), NONE, Imp::Task(list::find);
    "list.find_index", Linear, A(s_first), NONE, Imp::Task(list::find_index);
    "list.index_of", Linear, A(s_weight_two), OFFLOAD, Imp::Pure(list::index_of);
    "list.any", Linear, A(s_first), NONE, Imp::Task(list::any);
    "list.all", Linear, A(s_first), NONE, Imp::Task(list::all);
    "list.count", Linear, A(s_first), NONE, Imp::Task(list::count);
    "list.min", Linear, A(s_weight_first), OFFLOAD, Imp::Pure(list::min);
    "list.max", Linear, A(s_weight_first), OFFLOAD, Imp::Pure(list::max);
    "list.min_by", Linear, A(s_first), NONE, Imp::Task(list::min_by);
    "list.max_by", Linear, A(s_first), NONE, Imp::Task(list::max_by);
    "list.sort", NLogN, A(list::s_compare), OFFLOAD, Imp::Pure(list::sort);
    "list.reverse", Linear, A(s_first), OFFLOAD, Imp::Pure(list::reverse);
    "list.unique", NLogN, A(list::s_compare), OFFLOAD, Imp::Pure(list::unique);
    "list.unique_by", NLogN, A(s_first), NONE, Imp::Task(list::unique_by);
    "list.group_by", NLogN, A(s_first), NONE, Imp::Task(list::group_by);
    "list.partition", Linear, A(s_first), NONE, Imp::Task(list::partition);
    "list.chunk", Linear, A(s_first), OFFLOAD, Imp::Pure(list::chunk);
    "list.window", Linear, A(list::s_window), OFFLOAD, Imp::Pure(list::window);
    "list.zip", Linear, A(s_two), OFFLOAD, Imp::Pure(list::zip);
    "list.unzip", Linear, A(s_first), OFFLOAD, Imp::Pure(list::unzip);
    "list.enumerate", Linear, A(s_first), OFFLOAD, Imp::Pure(list::enumerate);
    "list.drop", Log, A(s_first), OFFLOAD, Imp::Pure(list::take_rest);
    "list.take_while", Linear, A(s_first), NONE, Imp::Task(list::take_while);
    "list.slice", Log, A(s_first), OFFLOAD, Imp::Pure(list::slice);
    "map.from", NLogN, A(list::s_compare), OFFLOAD, Imp::Pure(map::from);
    "map.len", Const, A(s_none), OFFLOAD, Imp::Pure(map::len);
    "map.is_empty", Const, A(s_none), OFFLOAD, Imp::Pure(map::is_empty);
    "map.has", Log, A(s_map_key), OFFLOAD, Imp::Pure(map::has);
    "map.remove", Log, A(s_map_key), OFFLOAD, Imp::Pure(map::remove);
    "map.update", Log, A(s_map_key), NONE, Imp::Task(map::update);
    "map.values", Linear, A(s_first), OFFLOAD, Imp::Pure(map::values);
    "map.entries", Linear, A(s_first), OFFLOAD, Imp::Pure(map::entries);
    "map.merge", Linear, A(s_weight_two), OFFLOAD, Imp::Pure(map::merge);
    "map.map_values", Linear, A(s_first), NONE, Imp::Task(map::map_values);
    "map.filter", Linear, A(s_first), NONE, Imp::Task(map::filter);
    "map.count_by", NLogN, A(s_first), NONE, Imp::Task(map::count_by);
    "json.stringify", Linear, A(s_weight_first), OFFLOAD, Imp::Pure(json::stringify);
    "json.schema", Linear, A(s_none), OFFLOAD, Imp::Pure(json::schema);
    "json.validate", Product, A(s_product), OFFLOAD, Imp::Pure(json::validate_);
    "json.set", Linear, A(s_two), OFFLOAD, Imp::Pure(json::set);
    "json.keys", Linear, A(s_first), OFFLOAD, Imp::Pure(json::keys);
    "json.type_of", Const, A(s_none), OFFLOAD, Imp::Pure(json::type_of);
    "json.merge", Linear, A(s_weight_two), OFFLOAD, Imp::Pure(json::merge);
    "json.patch", Product, A(json::s_patch), OFFLOAD, Imp::Pure(json::patch);
    "json.diff", Product, A(s_product), OFFLOAD, Imp::Pure(json::diff_);
    "json.equal", Linear, A(s_weight_two), OFFLOAD, Imp::Pure(json::equal);
    // ---- end of stage 8 ----
    "math.abs", Const, A(s_none), NONE, Imp::Pure(math_abs);
    "math.min", Const, A(s_none), NONE, Imp::Pure(math_min);
    "math.max", Const, A(s_none), NONE, Imp::Pure(math_max);
    // ---- stage 9: math (the scalar built-ins are `const`; abs, min and max are above) ----
    "math.sign", Const, A(s_none), OFFLOAD, Imp::Pure(math::sign);
    "math.clamp", Const, A(s_none), OFFLOAD, Imp::Pure(math::clamp);
    "math.floor", Const, A(s_none), OFFLOAD, Imp::Pure(math::floor);
    "math.ceil", Const, A(s_none), OFFLOAD, Imp::Pure(math::ceil);
    "math.round", Const, A(s_none), OFFLOAD, Imp::Pure(math::round);
    "math.trunc", Const, A(s_none), OFFLOAD, Imp::Pure(math::trunc);
    "math.to_float", Const, A(s_none), OFFLOAD, Imp::Pure(math::to_float);
    "math.sqrt", Const, A(s_none), OFFLOAD, Imp::Pure(math::sqrt);
    "math.pow", Const, A(s_none), OFFLOAD, Imp::Pure(math::pow);
    "math.exp", Const, A(s_none), OFFLOAD, Imp::Pure(math::exp);
    "math.ln", Const, A(s_none), OFFLOAD, Imp::Pure(math::ln);
    "math.log2", Const, A(s_none), OFFLOAD, Imp::Pure(math::log2);
    "math.log10", Const, A(s_none), OFFLOAD, Imp::Pure(math::log10);
    "math.is_nan", Const, A(s_none), OFFLOAD, Imp::Pure(math::is_nan);
    "math.mean", Linear, A(s_list), OFFLOAD, Imp::Pure(math::mean);
    "math.variance", Linear, A(s_list), OFFLOAD, Imp::Pure(math::variance);
    "math.stdev", Linear, A(s_list), OFFLOAD, Imp::Pure(math::stdev);
    "math.softmax", Linear, A(s_list), OFFLOAD, Imp::Pure(math::softmax);
    "math.argmax", Linear, A(s_list), OFFLOAD, Imp::Pure(math::argmax);
    "math.argmin", Linear, A(s_list), OFFLOAD, Imp::Pure(math::argmin);
    "math.entropy", Linear, A(s_list), OFFLOAD, Imp::Pure(math::entropy);
    "math.median", NLogN, A(s_list), OFFLOAD, Imp::Pure(math::median);
    "math.percentile", NLogN, A(s_list), OFFLOAD, Imp::Pure(math::percentile);
    "math.mode", NLogN, A(s_list), OFFLOAD, Imp::Pure(math::mode);
    // ---- end of stage 9's math ----
    // ---- stage 9, continued: hash, diff, template, vec, path, url and codec ----
    "hash.sha256", Linear, A(s_first), OFFLOAD, Imp::Pure(hash::sha256);
    "hash.blake3", Linear, A(s_first), OFFLOAD, Imp::Pure(hash::blake3);
    "hash.stable", Linear, A(s_weight_first), NONE, Imp::Task(hash::stable);
    "hash.short", Linear, A(s_weight_first), NONE, Imp::Task(hash::short);
    "diff.lines", Product, A(s_lines), SCANS_OFFLOAD, Imp::Pure(diff::lines);
    "diff.words", Product, A(s_words), SCANS_OFFLOAD, Imp::Pure(diff::words);
    "diff.unified", Product, A(s_unified), SCANS_OFFLOAD, Imp::Pure(diff::unified);
    "diff.apply", Linear, A(s_two), OFFLOAD, Imp::Pure(diff::apply);
    "diff.stats", Linear, A(s_weight_first), OFFLOAD, Imp::Pure(diff::stats);
    "template.render", Linear, A(s_template), NONE, Imp::Task(template::render);
    "template.names", Linear, A(s_first), OFFLOAD, Imp::Pure(template::names);
    "vec.dot", Linear, A(s_weight_two_lists), OFFLOAD, Imp::Pure(vec::dot);
    "vec.norm", Linear, A(s_vec), OFFLOAD, Imp::Pure(vec::norm);
    "vec.normalize", Linear, A(s_vec), OFFLOAD, Imp::Pure(vec::normalize);
    "vec.cosine", Linear, A(s_weight_two_lists), OFFLOAD, Imp::Pure(vec::cosine);
    "vec.add", Linear, A(s_weight_two_lists), OFFLOAD, Imp::Pure(vec::add);
    "vec.mean", Linear, A(s_vec), OFFLOAD, Imp::Pure(vec::mean);
    "vec.top_k", NLogN, A(s_top_k), OFFLOAD, Imp::Pure(vec::top_k);
    "path.join", Linear, A(s_weight_first), OFFLOAD, Imp::Pure(path::join);
    "path.parent", Linear, A(s_first), OFFLOAD, Imp::Pure(path::parent);
    "path.name", Linear, A(s_first), OFFLOAD, Imp::Pure(path::name);
    "path.stem", Linear, A(s_first), OFFLOAD, Imp::Pure(path::stem);
    "path.ext", Linear, A(s_first), OFFLOAD, Imp::Pure(path::ext);
    "path.normalize", Linear, A(s_first), OFFLOAD, Imp::Pure(path::normalize);
    "path.is_absolute", Linear, A(s_first), OFFLOAD, Imp::Pure(path::is_absolute);
    "path.relative_to", Linear, A(s_two), OFFLOAD, Imp::Pure(path::relative_to);
    "url.parse", Linear, A(s_first), OFFLOAD, Imp::Pure(url::parse);
    "url.host", Linear, A(s_first), OFFLOAD, Imp::Pure(url::host);
    "url.with_query", Linear, A(s_with_query), OFFLOAD, Imp::Pure(url::with_query);
    "url.encode", Linear, A(s_first), OFFLOAD, Imp::Pure(url::encode);
    "url.decode", Linear, A(s_first), OFFLOAD, Imp::Pure(url::decode);
    "codec.base64_encode", Linear, A(s_first), OFFLOAD, Imp::Pure(codec::base64_encode);
    "codec.base64_decode", Linear, A(s_first), OFFLOAD, Imp::Pure(codec::base64_decode);
    "codec.hex_encode", Linear, A(s_first), OFFLOAD, Imp::Pure(codec::hex_encode);
    "codec.hex_decode", Linear, A(s_first), OFFLOAD, Imp::Pure(codec::hex_decode);
    "codec.csv_parse", Linear, A(s_first), OFFLOAD, Imp::Pure(codec::csv_parse);
    "codec.csv_write", Linear, A(s_weight_first), OFFLOAD, Imp::Pure(codec::csv_write);
    // ---- slice D4: `either`, `maybe`, `list.scan`, `list.zip_with`, the internal `list.comprehend` ----
    "either.map", Const, A(s_none), NONE, Imp::Task(either::map);
    "either.and_then", Const, A(s_none), NONE, Imp::Task(either::and_then);
    "either.map_err", Const, A(s_none), NONE, Imp::Task(either::map_err);
    "either.or_else", Const, A(s_none), NONE, Imp::Task(either::or_else);
    "either.unwrap_or", Const, A(s_none), NONE, Imp::Pure(either::unwrap_or);
    "either.unwrap_or_else", Const, A(s_none), NONE, Imp::Task(either::unwrap_or_else);
    "either.or_raise", Const, A(s_none), NONE, Imp::Pure(either::or_raise);
    "either.ok", Const, A(s_none), NONE, Imp::Pure(either::ok);
    "either.is_ok", Const, A(s_none), NONE, Imp::Pure(either::is_ok);
    "either.is_err", Const, A(s_none), NONE, Imp::Pure(either::is_err);
    "either.zip", Const, A(s_none), NONE, Imp::Pure(either::zip);
    "either.sequence", Linear, A(s_first), OFFLOAD, Imp::Pure(either::sequence);
    "either.traverse", Linear, A(s_first), NONE, Imp::Task(either::traverse);
    "maybe.map", Const, A(s_none), NONE, Imp::Task(maybe::map);
    "maybe.and_then", Const, A(s_none), NONE, Imp::Task(maybe::and_then);
    "maybe.or_else", Const, A(s_none), NONE, Imp::Task(maybe::or_else);
    "maybe.unwrap_or_else", Const, A(s_none), NONE, Imp::Task(maybe::unwrap_or_else);
    "maybe.ok_or", Const, A(s_none), NONE, Imp::Pure(maybe::ok_or);
    "maybe.filter", Const, A(s_none), NONE, Imp::Task(maybe::filter);
    "maybe.zip", Const, A(s_none), NONE, Imp::Pure(maybe::zip);
    "maybe.is_some", Const, A(s_none), NONE, Imp::Pure(maybe::is_some);
    "maybe.is_none", Const, A(s_none), NONE, Imp::Pure(maybe::is_none);
    "list.scan", Linear, A(s_first), NONE, Imp::Task(list::scan);
    "list.zip_with", Linear, A(s_two), NONE, Imp::Task(list::zip_with);
    "list.comprehend", Linear, A(s_first), NONE, Imp::Task(list::comprehend);
    // ---- end of slice D4 ----
    // ---- frames (stage 10) ----
    "question", Const, A(s_none), NONE, Imp::Pure(crate::frame::meta::question);
    #[cfg(all(test, feature = "r6-token-pilot"))]
    "r6_token.check_write", Const, A(s_none), NONE, Imp::Pure(super::checked_token::check_write);
    #[cfg(all(test, feature = "r6-token-pilot"))]
    "r6_token.check_edit", Const, A(s_none), NONE, Imp::Pure(super::checked_token::check_edit);
}

/// The table index of the built-in a program calls `name`.
pub(crate) fn lookup(name: &str) -> Option<u16> {
    BUILTINS
        .iter()
        .position(|b| b.name == name)
        .and_then(|i| u16::try_from(i).ok())
}

/// Every built-in this stage implements, with its cost class (for documentation and tests).
#[must_use]
pub fn implemented() -> Vec<(&'static str, Class)> {
    BUILTINS.iter().map(|b| (b.name, b.class)).collect()
}
