//! Regression guards for two quadratic costs of reading a local through a long chain of flow
//! nodes that leave it alone or write it:
//!
//! ```lua
//! ---@param h H
//! local function f(h)
//!   if h.a then elseif h.b then end -- n times
//!   return h
//! end
//!
//! local function g()
//!   local x = 0
//!   x = x + 1 -- n times
//!   return x
//! end
//! ```
//!
//! A value read met the memo only where it started, so each read walked back through every
//! earlier untouched merge, or every earlier write: n reads × n nodes. 0.25.1 is linear here.

use crate::semantic_model::flow::flow_metrics;
use crate::{LuaType, VirtualWorkspace};
use emmylua_parser::{LuaAstNode, LuaIndexExpr, LuaNameExpr};

fn untouched_merge_chain(n: usize) -> String {
    let mut content = String::from(
        "---@class H\n---@field a? boolean\n---@field b? boolean\n\n---@param h H\nlocal function f(h)\n",
    );
    for _ in 0..n {
        content.push_str("  if h.a then elseif h.b then end\n");
    }
    content.push_str("  return h\nend\nreturn f\n");
    content
}

fn reassigned_chain(n: usize) -> String {
    let mut content = String::from("local function g()\n  local x = 0\n");
    for _ in 0..n {
        content.push_str("  x = x + 1\n");
    }
    content.push_str("  return x\nend\nreturn g\n");
    content
}

/// Flow steps to read every `name` in `source`, and the type of the last read.
fn read_steps(source: &str, name: &str) -> (u64, String) {
    let mut ws = VirtualWorkspace::new();
    let fid = ws.def_file("chain.lua", source);
    let model = ws.analysis.semantic_model(fid);
    flow_metrics::reset();
    let mut last = None;
    for expr in model.chunk().expect("chunk").descendants::<LuaNameExpr>() {
        if expr.get_name_text().as_deref() == Some(name) {
            last = Some(model.type_of_expr_at(expr.get_syntax_id(), expr.get_position()));
        }
    }
    let steps = flow_metrics::trace_steps() + flow_metrics::branch_scan_steps();
    (steps, ws.humanize_type(last.expect("a read")))
}

/// Steps at n = 16, 64, 256 stay within twice a linear extrapolation from n = 16, and the last
/// read has the type `expected` at every n.
fn assert_linear(what: &str, expected: &str, read_at: impl Fn(usize) -> (u64, String)) {
    let measurements: Vec<_> = [16usize, 64, 256]
        .into_iter()
        .map(|n| {
            let (steps, ty) = read_at(n);
            assert_eq!(ty, expected, "type of the last read for {n} {what}");
            (n, steps)
        })
        .collect();
    let (n_first, steps_first) = measurements[0];
    assert!(steps_first > 0, "no flow steps counted: {measurements:?}");
    for (n, steps) in &measurements {
        let bound = steps_first * (*n as u64) / (n_first as u64) * 2;
        assert!(
            *steps <= bound,
            "{steps} flow steps for {n} {what} (bound {bound}, linear from n = {n_first}): \
             each read walks back through all earlier ones. All: {measurements:?}"
        );
    }
}

#[test]
fn reads_past_untouched_merges_stay_linear() {
    assert_linear("conditionals", "H", |n| {
        read_steps(&untouched_merge_chain(n), "h")
    });
}

#[test]
fn reads_of_a_reassigned_local_stay_linear() {
    assert_linear("writes", "integer", |n| {
        read_steps(&reassigned_chain(n), "x")
    });
}

#[test]
fn p11_member_flow_nested_diamonds_do_not_expand_exponentially() {
    for (count, loop_summary) in [4, 8, 32, 64]
        .into_iter()
        .flat_map(|count| [(count, false), (count, true)])
    {
        let mut ws = VirtualWorkspace::new();
        let mut source = String::from("local box = { value = 1 }\n");
        if loop_summary {
            source.push_str("for j = 1, 1 do touch() end\n");
        }
        for _ in 0..count {
            source.push_str("if flag then if other then touch() end end\n");
        }
        source.push_str("local result = box.value\n");
        let fid = ws.def_file("members.lua", &source);
        let model = ws.analysis.semantic_model(fid);
        let expr = model
            .chunk()
            .unwrap()
            .descendants::<LuaIndexExpr>()
            .last()
            .unwrap();
        let member = model.resolve_member(&expr).unwrap().member_id.unwrap();
        flow_metrics::reset();
        // Isolate member tracing: the owner declaration has its own flow cache.
        let ty = model.type_of_member_at(&member, expr.get_position());
        let steps = flow_metrics::trace_steps();
        assert!(model.type_check(&ty, &LuaType::Number), "{ty:?}");
        assert!(
            steps < 100 + 150 * count,
            "{count} nested diamonds took {steps} steps"
        );
    }
}

#[test]
fn p11_member_flow_cache_keeps_branch_casts_and_members_distinct() {
    let mut ws = VirtualWorkspace::new();
    let fid = ws.def_file(
        "casts.lua",
        r#"
        local box = { value = 1, other = "unchanged" }
        if flag then
            ---@cast box.value string
            local cast_value = box.value
        else
            local original_value = box.value
        end
        local other_value = box.other
    "#,
    );
    let model = ws.analysis.semantic_model(fid);
    let expressions: Vec<_> = model
        .chunk()
        .unwrap()
        .descendants::<LuaIndexExpr>()
        .collect();
    let reads: Vec<_> = expressions
        .iter()
        .map(|expr| model.type_of_expr_at(expr.get_syntax_id(), expr.get_position()))
        .collect();
    assert_eq!(reads.len(), 4, "{reads:?}");
    // The cast target is read before applying the cast.
    assert!(model.type_check(&reads[0], &LuaType::Number), "{reads:?}");
    assert_eq!(reads[1], LuaType::String);
    assert!(
        model.type_check(&reads[2], &LuaType::Number),
        "{:?}",
        reads[2]
    );
    assert!(
        model.type_check(&reads[3], &LuaType::String),
        "{:?}",
        reads[3]
    );
    // The same model may serve queries in either order.
    for (expr, expected) in expressions.iter().zip(&reads).rev() {
        assert_eq!(
            &model.type_of_expr_at(expr.get_syntax_id(), expr.get_position()),
            expected
        );
    }
}

#[test]
fn p11_sequential_loop_summaries_do_not_expand_exponentially() {
    use emmylua_parser::LuaNameExpr;
    for unrelated_cycle in [
        "",
        "local function retry(t) ::again:: if t then goto again end end\n",
    ] {
        for count in [4, 8] {
            let mut ws = VirtualWorkspace::new();
            let mut source = unrelated_cycle.to_string();
            source.push_str(
                "---@param values boolean[]\nlocal function f(values)\nlocal result = 1\n",
            );
            for _ in 0..count {
                source.push_str(
                    "for _, value in pairs(values) do if value then result = 2 end end\n",
                );
            }
            source.push_str("return result\nend");
            let fid = ws.def_file("loops.lua", &source);
            let model = ws.analysis.semantic_model(fid);
            let name = model
                .chunk()
                .unwrap()
                .descendants::<LuaNameExpr>()
                .last()
                .unwrap();
            let tree = model.flow_tree().unwrap();
            let flow = tree.get_flow_id_at(name.get_position()).unwrap();
            assert!(tree.is_loop_reachable(flow));
            assert!(!tree.is_in_cycle(flow));
            flow_metrics::reset();
            let ty = model.type_of_expr_at(name.get_syntax_id(), name.get_position());
            assert!(!ty.is_unknown() && !ty.is_never());
            let entries = flow_metrics::trace_decl_entries();
            assert!(
                entries < 100 * count,
                "{count} loops took {entries} trace entries"
            );
        }
    }
}

#[test]
fn p11_loop_summary_cache_preserves_branch_casts() {
    use emmylua_parser::LuaNameExpr;
    let mut ws = VirtualWorkspace::new_with_init_std_lib();
    let fid = ws.def_file(
        "casts.lua",
        r#"
---@param values string[]
---@param flag boolean
local function f(values, flag)
    local result = nil
    for _, value in pairs(values) do result = value end
    if result then
        print(result)
    end
    if flag then
        ---@cast result string
        print(result)
    else
        ---@cast result nil
        print(result)
    end
    print(result)
end
"#,
    );
    let model = ws.analysis.semantic_model(fid);
    let names = model
        .chunk()
        .unwrap()
        .descendants::<LuaNameExpr>()
        .filter(|name| {
            name.get_name_text().as_deref() == Some("result")
                && !name
                    .syntax()
                    .ancestors()
                    .any(|node| node.kind() == emmylua_parser::LuaSyntaxKind::DocTagCast.into())
        })
        .collect::<Vec<_>>();
    let reads = &names[names.len() - 4..];
    for order in [[0, 1, 2, 3], [3, 2, 1, 0]] {
        for i in order {
            let name = &reads[i];
            let ty = model.type_of_expr_at(name.get_syntax_id(), name.get_position());
            assert_eq!(
                ws.humanize_type(ty),
                ["string", "string", "nil", "string?"][i],
                "read {i}"
            );
        }
    }
}
