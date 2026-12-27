//! Conservative loop-entry transfer for declarations written by a later iteration.
//!
//! Re-entry uses the widened declaration as a cycle seed. An RHS already in
//! progress is skipped and marks the result incomplete; cycles discovered during
//! RHS inference are caught by the surrounding incompleteness-revision check.
//! Incomplete results remain provisional only for the current query. The outer
//! query scope discards them so a later query can retry with completed inputs.
//!
//! This transfer collects same-closure syntactic assignments. It does not summarize
//! captured-local mutations performed by called nested closures; that requires
//! interprocedural value effects beyond this loop-entry approximation.

mod numeric_loops;
mod reachability;

#[cfg(test)]
mod scale_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod zero_iteration_tests;

use super::{
    FlowId, LuaType, SemanticId, SemanticModel, cache::CacheEntry, type_of_decl_at_flow_id,
    widen_const_type,
};
use crate::semantic_model::infer::overload::{CallArg, select_callable_all};
use crate::semantic_model::infer::vm::variadic_base_type;
use crate::{Decl, DeclKind, LuaFunctionType, semantic_db::flow::FlowNodeKind};
use emmylua_parser::{
    BinaryOperator, LuaAstNode, LuaCallExpr, LuaClosureExpr, LuaDocTagAs, LuaExpr, LuaLiteralToken,
    LuaStat, LuaSyntaxId, LuaSyntaxKind, LuaVarExpr,
};

pub(super) fn loop_carried_type(
    model: &SemanticModel,
    decl: &SemanticId,
    syntax: LuaSyntaxId,
    entry: FlowId,
) -> Option<LuaType> {
    // Loop syntax and entry belong to this querying file view. A foreign
    // declaration has no transfer here and must not poison its owning view.
    // For this immutable CFG, entry is the first antecedent of the unique loop
    // label for syntax; it cannot vary independently of this cache key.
    let key = (model.file_id(), syntax, decl.clone());
    let cached = model.cache.borrow().loop_carried.get(&key).cloned();
    if let Some(cached) = cached {
        return match cached {
            CacheEntry::Ready(ty) => ty,
            // A cycle has no completed loop result yet; seed from the declaration.
            CacheEntry::InProgress => {
                model.cache.borrow().mark_incomplete();
                model.type_of_decl(decl).map(widen_const_type)
            }
            // A provisional value is usable as a seed, never as a completed fact.
            CacheEntry::Provisional(ty) => {
                model.cache.borrow().mark_incomplete();
                ty
            }
        };
    }
    model
        .cache
        .borrow_mut()
        .loop_carried
        .insert(key.clone(), CacheEntry::InProgress);
    let revision = model.cache.borrow().revision();
    let value = compute(model, decl, syntax, entry);
    let mut cache = model.cache.borrow_mut();
    // A nested incomplete dependency keeps even a None result provisional; the
    // query must retry rather than publish that temporary absence as a ready fact.
    let result = CacheEntry::finish(value.clone(), cache.is_complete(revision));
    cache.loop_carried.insert(key, result);
    value
}

/// A bare local starts at nil if it has no prior write and the loop and all
/// assignments share its closure. A prior write may itself be unresolved,
/// and captured assignments can run out of source order.
fn is_uninitialized_local(model: &SemanticModel, info: &Decl, loop_syntax: LuaSyntaxId) -> bool {
    let start = loop_syntax.get_range().start();
    if !matches!(info.kind, DeclKind::Local { is_iter: false, .. })
        || info.value_expr_syntax.is_some()
        || info.module_path.is_some()
        || info.delayed_definition
        || !super::declaration_is_in_query_closure(model, &info.id, start)
    {
        return false;
    }
    let Some(tree) = model.flow_tree() else {
        return false;
    };
    tree.decl_assignment_flows(&info.id).all(|flow| {
        let Some(write) = tree
            .get_flow_node(flow)
            .and_then(|node| node.kind.assignment_syntax())
        else {
            return false;
        };
        let offset = write.get_range().start();
        offset > start && super::declaration_is_in_query_closure(model, &info.id, offset)
    })
}

fn compute(
    model: &SemanticModel,
    decl: &SemanticId,
    syntax: LuaSyntaxId,
    entry: FlowId,
) -> Option<LuaType> {
    let facts = model.file_facts()?;
    // Foreign declarations have no transfer in this file view.
    let info = facts.decl_by_id(decl)?;
    let tree = model.syntax_tree()?;
    let node = syntax.to_node_from_root(&tree.get_red_root())?;
    // A local created inside the loop starts fresh each iteration.
    if matches!(info.kind, DeclKind::Local { .. })
        && node.text_range().contains_range(info.name_range)
    {
        return None;
    }
    let mut assigned = loop_assignments(model, decl, &node)?;
    assigned.retain(|rhs| {
        !rhs.is_some_and(|(syntax, slot)| {
            slot == 0 && super::is_decl_self_assignment(model, decl, syntax)
        })
    });
    if assigned.is_empty() {
        return None;
    }
    // Declared contracts bound all iterations; assignment checking enforces them.
    // Parameter docs are keyed by name, not their order in the comment. A local
    // shadow with the same name must not inherit the parameter's contract.
    let annotated_param = matches!(info.kind, DeclKind::Param)
        && facts
            .signature_and_param_index_of_decl(info)
            .and_then(|(signature, _)| signature.docs.as_ref())
            .is_some_and(|docs| docs.param_types.iter().any(|(name, _)| name == &info.name));
    if info.doc_type_syntax.is_some() || annotated_param {
        return model.type_of_decl(decl);
    }
    // This transfer widens syntactic writes; it is not a general iterative
    // solver for recursively evolving structural types. Unresolved RHS queries
    // retain uncertainty and keep their result provisional for later queries.
    // Only refine the entry seed. A recursive global or an unresolved
    // initializer keeps its unknown contribution alongside later writes.
    let entry_type = type_of_decl_at_flow_id(model, decl, entry);
    let initial = if entry_type.is_unknown() && is_uninitialized_local(model, info, syntax) {
        LuaType::Nil
    } else {
        entry_type
    };
    let structural_entry = has_structural_shape(&initial);
    let initial = widen_const_type(initial);
    // Resolve the independent operand instead of recursing into a scalar
    // accumulator. A provisional result cannot establish a table element type.
    if matches!(
        initial,
        LuaType::Integer | LuaType::Number | LuaType::String
    ) && matches!(info.kind, DeclKind::Local { .. })
        && let Some(result) = accumulator_type(model, decl, &node, &assigned, &initial)
    {
        return Some(result);
    }
    // A recursive argument read can use the guarded entry type if every write
    // preserves it. loop_carried_type replaces this seed when compute returns.
    if assigned
        .iter()
        .all(|rhs| call_preserves_numeric_type(model, *rhs, &initial))
    {
        model.cache.borrow_mut().loop_carried.insert(
            (model.file_id(), syntax, decl.clone()),
            CacheEntry::Provisional(Some(initial.clone())),
        );
    }
    let mut types = vec![initial];
    for rhs in assigned {
        let self_dependent = rhs.is_some_and(|(syntax, _)| {
            references_decl(model, syntax, decl) && !is_identity_write(model, syntax, decl)
        });
        // A single transfer cannot enumerate recursively shrinking/growing
        // structures (for example value = value.next). Keep explicit uncertainty
        // instead of presenting the first two shapes as the entire loop domain.
        if self_dependent && structural_entry {
            types.push(LuaType::Unknown);
        }
        if let Some((syntax, _)) = rhs
            && matches!(
                model
                    .cache
                    .borrow()
                    .expr_type
                    .get(&(model.file_id(), syntax)),
                Some(CacheEntry::InProgress)
            )
        {
            // The current RHS asks for its own loop-entry input. Seed that
            // cycle from the entry and other writes, not an unknown RHS value.
            // Leave a provisional result so a later query retries after the outer
            // expression completes; this does not schedule another query.
            model.cache.borrow().mark_incomplete();
            continue;
        }
        let typ = rhs
            .map(|(syntax, slot)| {
                let ty = super::type_of_expr_with_cast(model, syntax, super::ExprCastMode::AsOnly);
                if matches!(ty, LuaType::Unknown | LuaType::Any) {
                    // An unresolved whole call gives no reliable return slots;
                    // preserve uncertainty instead of claiming a later slot is nil.
                    ty
                } else {
                    // Result slots unpack expression values, not callable return
                    // types: a closure is itself the value at slot zero.
                    ty.get_result_slot_type(slot).unwrap_or(LuaType::Nil)
                }
            })
            .unwrap_or(LuaType::Nil);
        // The structural entry already contributed Unknown before a possible
        // InProgress RHS skip; avoid adding the same uncertainty a second time.
        if self_dependent && !structural_entry && has_structural_shape(&typ) {
            types.push(LuaType::Unknown);
        }
        types.push(widen_const_type(typ));
    }
    Some(LuaType::from_vec(types))
}

/// Fold all compatible scalar updates. A cast or an unsupported write
/// defers the entire loop to the general transfer.
fn accumulator_type(
    model: &SemanticModel,
    decl: &SemanticId,
    node: &emmylua_parser::LuaSyntaxNode,
    writes: &[Option<(LuaSyntaxId, usize)>],
    initial: &LuaType,
) -> Option<LuaType> {
    let (Some(tree), Some(chunk)) = (model.flow_tree(), model.chunk()) else {
        return None;
    };
    let has_cast = tree.casts_in(node.text_range()).any(|cast| match cast {
        FlowNodeKind::TagCast(ptr) => ptr
            .to_node(&chunk)
            .is_some_and(|tag| super::cast_targets_decl(model, decl, &tag)),
        FlowNodeKind::AsCast(ptr) => ptr
            .to_node(&chunk)
            .is_some_and(|tag| inline_cast_touches_write(&tag, writes)),
        _ => false,
    });
    if has_cast {
        return None;
    }
    let fold = |input: LuaType| {
        writes.iter().try_fold(input, |current, write| {
            // Extra return slots need the general transfer.
            let Some((syntax, 0)) = write else {
                return None;
            };
            scalar_update(model, decl, *syntax, current)
        })
    };
    let result = fold(initial.clone())?;
    // The next iteration starts with the widened type. An earlier call may
    // accept only integers, so check the writes once more after widening.
    if *initial == LuaType::Integer && result == LuaType::Number {
        return fold(result);
    }
    Some(result)
}

/// An inline assertion can override the whole write or one of its operands.
fn inline_cast_touches_write(tag: &LuaDocTagAs, writes: &[Option<(LuaSyntaxId, usize)>]) -> bool {
    let Some(target) = super::inline_cast_target(tag) else {
        return false;
    };
    writes
        .iter()
        .flatten()
        .any(|(syntax, _)| syntax.get_range().intersect(target.get_range()).is_some())
}

/// Accept literal resets, addition, subtraction, concatenation and numeric calls.
/// An independent operand can widen an integer total to number. Require a
/// complete query so an indirect dependency cannot certify its own type.
fn scalar_update(
    model: &SemanticModel,
    decl: &SemanticId,
    syntax: LuaSyntaxId,
    current: LuaType,
) -> Option<LuaType> {
    let chunk = model.chunk()?;
    let node = syntax.to_node_from_root(chunk.syntax())?;
    let expr = super::guards::unparenthesized(LuaExpr::cast(node)?)?;
    if let LuaExpr::CallExpr(call) = expr {
        return model
            .require_complete(|| numeric_call_update(model, decl, &call, current))
            .ok()?;
    }
    let LuaExpr::BinaryExpr(binary) = expr else {
        let reset = scalar_literal(&expr)?;
        // Widen monotonically regardless of the order of resets and additions.
        return match (&current, &reset) {
            (LuaType::Number, LuaType::Integer) | (LuaType::Integer, LuaType::Number) => {
                Some(LuaType::Number)
            }
            _ if reset == current => Some(current),
            _ => None,
        };
    };
    let op = binary.get_op_token()?.get_op();
    match (&current, op) {
        (LuaType::Integer | LuaType::Number, BinaryOperator::OpAdd | BinaryOperator::OpSub)
        | (LuaType::String, BinaryOperator::OpConcat) => {}
        _ => return None,
    }
    let (left, right) = binary.get_exprs()?;
    let left = super::guards::unparenthesized(left)?;
    let right = super::guards::unparenthesized(right)?;
    let is_accumulator = |value: &LuaExpr| {
        matches!(value, LuaExpr::NameExpr(name)
            if model.resolve_name(name.get_position()).as_ref() == Some(decl))
    };
    let operand = if is_accumulator(&left) {
        right
    } else if is_accumulator(&right) {
        left
    } else {
        return None;
    };
    let ty = independent_operand_type(model, decl, &operand)?;
    match (&current, &ty) {
        // Restrict concatenation to known built-in string and numeric operands.
        (LuaType::String, LuaType::String | LuaType::Number | LuaType::Integer) => Some(current),
        // Match normal arithmetic inference, including an untyped iterator
        // value. A provisional query above is different from a known Unknown.
        (
            LuaType::Number | LuaType::Integer,
            LuaType::Number | LuaType::Integer | LuaType::Unknown,
        ) => Some(super::binary_type(model, op, &current, &ty)),
        _ => None,
    }
}

/// Check a numeric recurrence using the loop input for the accumulator argument.
/// Re-inferring that argument through the assignment would make the result provisional.
fn numeric_call_update(
    model: &SemanticModel,
    decl: &SemanticId,
    call: &LuaCallExpr,
    current: LuaType,
) -> Option<LuaType> {
    if !matches!(current, LuaType::Integer | LuaType::Number)
        || call.is_colon_call()
        || !references_decl(model, call.get_syntax_id(), decl)
    {
        return None;
    }
    let callee = call.get_prefix_expr()?;
    if references_decl(model, callee.get_syntax_id(), decl) {
        return None;
    }
    let args = numeric_call_args(model, decl, call, &current)?;
    let mut signatures = model.callable_candidates_for_expr(&callee);
    // Require the whole overload set to be numeric. An unsupported signature
    // (including a literal-specific one) could apply on a later iteration.
    // variadic_base_type also passes ordinary parameter types through unchanged.
    for sig in &signatures {
        let plain_numeric = sig.get_params().iter().all(|(_, ty)| {
            matches!(
                ty.as_ref().and_then(variadic_base_type),
                Some(LuaType::Integer | LuaType::Number)
            )
        });
        if !plain_numeric || !sig.get_ret().is_number() {
            return None;
        }
    }

    // Unification can miss integer arguments passed to number parameters.
    // Establish applicability, including arity, before using any return type.
    signatures.retain(|sig| accepts_numeric_args(sig, &args));
    if signatures.is_empty() {
        return None;
    }
    // The input has already been widened. Never narrow a previous number to integer.
    if current == LuaType::Number {
        return Some(LuaType::Number);
    }
    if signatures.iter().all(|sig| sig.get_ret().is_integer()) {
        return Some(LuaType::Integer);
    }
    // Numeric compatibility is established. Rank ordinary calls without an
    // implicit receiver only to see whether integer precision is justified.
    let selected = select_callable_all(model, &signatures, &args, false, None);
    if !selected.is_empty() && selected.iter().all(|(sig, _)| sig.get_ret().is_integer()) {
        Some(LuaType::Integer)
    } else {
        // All applicable signatures return numbers, even if none wins unification.
        Some(LuaType::Number)
    }
}

/// The arguments have already been checked to be numbers. An implicit
/// receiver occupies a slot and cannot match a numeric argument.
fn accepts_numeric_args(sig: &LuaFunctionType, args: &[CallArg]) -> bool {
    let params = sig.get_variadic_params();
    args.len() >= params.get_min_len().unwrap_or(0)
        && args
            .iter()
            .enumerate()
            .all(|(i, arg)| match params.get_type(i) {
                Some(LuaType::Number) => true,
                Some(LuaType::Integer) => arg.ty.is_integer(),
                _ => false,
            })
}

fn numeric_call_args(
    model: &SemanticModel,
    decl: &SemanticId,
    call: &LuaCallExpr,
    current: &LuaType,
) -> Option<Vec<CallArg>> {
    let mut args = Vec::new();
    for arg in call.get_args_list()?.get_args() {
        let arg = super::guards::unparenthesized(arg)?;
        let syntax = arg.get_syntax_id();
        let ty = if references_decl(model, syntax, decl) {
            match arg {
                LuaExpr::NameExpr(_) => current.clone(),
                LuaExpr::BinaryExpr(_) => scalar_update(model, decl, syntax, current.clone())?,
                // Nested self-dependent calls need a separate recurrence proof.
                _ => return None,
            }
        } else {
            widen_const_type(model.type_of_expr_at(syntax, arg.get_position()))
        };
        // Leave multiple returns to normal inference, even inside parentheses.
        if !ty.is_number() {
            return None;
        }
        args.push(CallArg::new(ty));
    }
    Some(args)
}

fn scalar_literal(expr: &LuaExpr) -> Option<LuaType> {
    if let Some(number) = numeric_loops::literal_number(expr) {
        return match number {
            emmylua_parser::NumberResult::Int(_) => Some(LuaType::Integer),
            emmylua_parser::NumberResult::Float(_) => Some(LuaType::Number),
            _ => None,
        };
    }
    let LuaExpr::LiteralExpr(literal) = expr else {
        return None;
    };
    match super::literal_type(literal)? {
        LuaType::StringConst(_) => Some(LuaType::String),
        _ => None,
    }
}

fn independent_operand_type(
    model: &SemanticModel,
    decl: &SemanticId,
    operand: &LuaExpr,
) -> Option<LuaType> {
    if !matches!(operand, LuaExpr::NameExpr(_) | LuaExpr::CallExpr(_)) {
        return scalar_literal(operand);
    }
    if references_decl(model, operand.get_syntax_id(), decl) {
        return None;
    }
    let ty = model
        .require_complete(|| model.type_of_expr_at(operand.get_syntax_id(), operand.get_position()))
        .ok()?;
    Some(widen_const_type(ty.get_result_slot_type(0)?))
}

/// Check that every declared return for this slot is numeric and fits the entry type.
fn call_preserves_numeric_type(
    model: &SemanticModel,
    rhs: Option<(LuaSyntaxId, usize)>,
    entry: &LuaType,
) -> bool {
    let Some((syntax, slot)) = rhs else {
        return false;
    };
    if syntax.get_kind() != LuaSyntaxKind::CallExpr {
        return false;
    }
    let Some(callee) = model
        .chunk()
        .and_then(|chunk| syntax.to_node_from_root(chunk.syntax()))
        .and_then(LuaCallExpr::cast)
        .and_then(|call| call.get_prefix_expr())
    else {
        return false;
    };
    let signatures = model.callable_candidates_for_expr(&callee);
    !signatures.is_empty()
        && signatures.iter().all(|signature| {
            signature
                .get_ret()
                .get_result_slot_type(slot)
                .is_some_and(|result| {
                    result.is_number() && model.type_check_subtype(&result, entry)
                })
        })
}

fn loop_assignments(
    model: &SemanticModel,
    decl: &SemanticId,
    node: &emmylua_parser::LuaSyntaxNode,
) -> Option<Vec<Option<(LuaSyntaxId, usize)>>> {
    let closure = node
        .ancestors()
        .find_map(LuaClosureExpr::cast)
        .map(|c| c.get_syntax_id());
    // Include nested loops in this closure: their writes can reach a later outer
    // iteration. Repeated types collapse during widening. Nested closure bodies
    // are excluded; calling them needs a separate captured-value effect summary.
    let flow_tree = model.flow_tree()?;
    let reachable = reachability::reachable_flows(model);
    let mut assigned = Vec::new();
    // The first query scans this loop body; completed transfers are cached per
    // declaration/loop, and reachability is shared across declarations in the file.
    for statement in node.descendants().filter_map(LuaStat::cast) {
        if statement
            .ancestors::<LuaClosureExpr>()
            .next()
            .map(|c| c.get_syntax_id())
            != closure
        {
            continue;
        }
        if flow_tree
            .get_flow_id_at(statement.get_position())
            .and_then(|flow| reachable.get(flow.0 as usize))
            == Some(&false)
        {
            continue;
        }
        // Numeric loops with a statically empty range retain a possible body in
        // the CFG. Its writes cannot contribute to this outer loop transfer.
        if numeric_loops::is_in_unentered_body(model, &statement) {
            continue;
        }
        if definitely_exits_after(&statement, node) {
            continue;
        }
        let assignment = match statement {
            LuaStat::AssignStat(assignment) => assignment,
            LuaStat::FuncStat(function) => {
                // A function statement installs its closure in the named target;
                // its body is not executed. Qualified members do not rebind a local.
                if let Some(LuaVarExpr::NameExpr(name)) = function.get_func_name()
                    && model.resolve_name(name.get_position()).as_ref() == Some(decl)
                    && let Some(body) = function.get_closure()
                {
                    assigned.push(Some((body.get_syntax_id(), 0)));
                }
                continue;
            }
            _ => continue,
        };
        let (vars, values) = assignment.get_var_and_expr_list();
        for (index, var) in vars.iter().enumerate() {
            if let LuaVarExpr::NameExpr(name) = var
                && model.resolve_name(name.get_position()).as_ref() == Some(decl)
            {
                let value = values
                    .get(index)
                    .map(|value| (value.get_syntax_id(), 0))
                    .or_else(|| {
                        // get(index) failed, so index >= values.len(). Only a
                        // final call or bare vararg can supply additional result slots.
                        // For a, b, c = x, f(), c uses result slot 1 of f().
                        values
                            .last()
                            .filter(|value| expands_result_slots(value))
                            .map(|value| (value.get_syntax_id(), index + 1 - values.len()))
                    });
                assigned.push(value);
            }
        }
    }
    Some(assigned)
}

/// An unconditional exit following a write prevents it from reaching the next
/// iteration. A break from a nested loop can still reach this outer loop.
fn definitely_exits_after(statement: &LuaStat, target: &emmylua_parser::LuaSyntaxNode) -> bool {
    let enclosing = |node: &emmylua_parser::LuaSyntaxNode| {
        node.ancestors()
            .take_while(|node| node != target)
            .filter_map(LuaStat::cast)
    };
    let mut ancestors = enclosing(statement.syntax());
    while let Some(current) = ancestors.next() {
        let next = current
            .syntax()
            .siblings(rowan::Direction::Next)
            .skip(1)
            .filter_map(LuaStat::cast)
            .find(|stat| !matches!(stat, LuaStat::EmptyStat(_)));
        match next {
            None => continue,
            Some(LuaStat::ReturnStat(_)) => return true,
            Some(LuaStat::BreakStat(_)) => {
                let nested = ancestors.find(|stat| {
                    matches!(
                        stat,
                        LuaStat::WhileStat(_)
                            | LuaStat::RepeatStat(_)
                            | LuaStat::ForStat(_)
                            | LuaStat::ForRangeStat(_)
                    )
                });
                let Some(nested) = nested else {
                    return true;
                };
                ancestors = enclosing(nested.syntax());
            }
            Some(_) => return false,
        }
    }
    false
}

fn has_structural_shape(typ: &LuaType) -> bool {
    match typ {
        LuaType::TableConst(_)
        | LuaType::Object(_)
        | LuaType::Array(_)
        | LuaType::Tuple(_)
        | LuaType::Instance(_)
        | LuaType::Generic(_)
        | LuaType::TableGeneric(_)
        | LuaType::Intersection(_)
        | LuaType::Conditional(_)
        | LuaType::Mapped(_) => true,
        LuaType::Union(union) => union.into_vec().iter().any(has_structural_shape),
        _ => false,
    }
}

/// Assigning the same receiver unchanged cannot evolve its structural domain.
fn is_identity_write(model: &SemanticModel, syntax: LuaSyntaxId, decl: &SemanticId) -> bool {
    model.chunk().and_then(|chunk| syntax.to_node_from_root(chunk.syntax()))
        .and_then(LuaExpr::cast).and_then(super::guards::unparenthesized)
        .is_some_and(|expr| matches!(expr, LuaExpr::NameExpr(name) if model.resolve_name(name.get_position()).as_ref() == Some(decl)))
}

/// Parentheses suppress Lua's final-expression expansion. Dot and colon method
/// calls use the same CallExpr representation as other calls.
fn expands_result_slots(value: &LuaExpr) -> bool {
    match value {
        LuaExpr::CallExpr(_) => true,
        LuaExpr::LiteralExpr(literal) => {
            matches!(literal.get_literal(), Some(LuaLiteralToken::Dots(_)))
        }
        _ => false,
    }
}

pub(super) fn references_decl(
    model: &SemanticModel,
    syntax: LuaSyntaxId,
    decl: &SemanticId,
) -> bool {
    let key = (model.file_id(), syntax, decl.clone());
    if let Some(references) = model.cache.borrow().loop_rhs_dependencies.get(&key) {
        return *references;
    }
    // Name identity comes from immutable file facts, not provisional types.
    // resolve_name does not infer types or re-enter this syntax-only query, so
    // this cache needs no type-query InProgress sentinel.
    let references = model
        .syntax_tree()
        .and_then(|tree| syntax.to_node_from_root(&tree.get_red_root()))
        .is_some_and(|node| reads_decl(model, node, decl));
    model
        .cache
        .borrow_mut()
        .loop_rhs_dependencies
        .insert(key, references);
    references
}

/// Creating a closure does not evaluate its body. A closure passed to or used as
/// a call may execute during the RHS, so retain that dependency conservatively.
fn reads_decl(
    model: &SemanticModel,
    root: emmylua_parser::LuaSyntaxNode,
    decl: &SemanticId,
) -> bool {
    let range = root.text_range();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if LuaClosureExpr::can_cast(node.kind().into())
            && !node
                .ancestors()
                .skip(1)
                .take_while(|ancestor| {
                    range.contains_range(ancestor.text_range())
                        && !LuaClosureExpr::can_cast(ancestor.kind().into())
                })
                .any(|ancestor| LuaCallExpr::can_cast(ancestor.kind().into()))
        {
            continue;
        }
        if let Some(name) = emmylua_parser::LuaNameExpr::cast(node.clone())
            && model.resolve_name(name.get_position()).as_ref() == Some(decl)
        {
            return true;
        }
        pending.extend(node.children());
    }
    false
}
