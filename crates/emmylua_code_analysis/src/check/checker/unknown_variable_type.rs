//! Report each local at its first unsuppressed read with type `unknown` in source order.

use emmylua_parser::{
    LuaAssignStat, LuaAstNode, LuaComment, LuaExpr, LuaFuncStat, LuaStat, LuaSyntaxNode,
};
use hashbrown::HashSet;

use super::{CheckContext, Checker};
use crate::semantic_db::def::DeclKind;
use crate::semantic_model::SemanticModel;
use crate::{DiagnosticCode, LuaType};

pub struct UnknownVariableTypeChecker;

impl Checker for UnknownVariableTypeChecker {
    const CODES: &[DiagnosticCode] = &[DiagnosticCode::UnknownVariableType];

    fn check(context: &mut CheckContext<'_>, model: &SemanticModel<'_>) {
        let (Some(facts), Some(tree)) = (model.file_facts(), model.syntax_tree()) else {
            return;
        };
        let root = tree.get_red_root();
        let mut reported = HashSet::new();
        let code = DiagnosticCode::UnknownVariableType;
        // FileFacts records name uses on entry during a source-order syntax walk.
        for usage in &facts.name_uses {
            let range = usage.syntax.get_range();
            if usage.name.starts_with('_') || !context.is_diagnostic_enabled(code, range) {
                continue;
            }
            let Some(id) = model.resolve_name(range.start()) else {
                continue;
            };
            if reported.contains(&id) {
                continue;
            }
            let Some(decl) = facts.decl_by_id(&id) else {
                continue;
            };
            // Both forms of for loop introduce locals. Parameters have their own kind.
            if !matches!(decl.kind, DeclKind::Local { .. }) {
                continue;
            }

            let Some(expr) = usage
                .syntax
                .to_node_from_root(&root)
                .and_then(LuaExpr::cast)
            else {
                continue;
            };
            if is_assignment_target(expr.syntax()) || in_annotation(expr.syntax()) {
                continue;
            }

            // A known read on one branch does not settle the type on another.
            // Only a completed query can distinguish unknown from incomplete inference.
            let ty = model.require_complete(|| model.type_of_expr_node(&expr));
            if !matches!(ty, Ok(LuaType::Unknown)) {
                continue;
            }
            reported.insert(id);
            context.add_diagnostic(
                code,
                range,
                t!(
                    "Type of local variable `%{name}` is unknown",
                    name = usage.name
                ),
            );
        }
    }
}

// A name inside a cast reaches its comment before the containing statement.
// For ordinary reads we can stop at the nearest statement.
fn in_annotation(node: &LuaSyntaxNode) -> bool {
    node.ancestors()
        .take_while(|parent| !LuaStat::can_cast(parent.kind().into()))
        .any(|parent| LuaComment::can_cast(parent.kind().into()))
}

// Assigning to x is a write, but assigning to x.field still reads x.
fn is_assignment_target(node: &LuaSyntaxNode) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    if let Some(assign) = LuaAssignStat::cast(parent.clone()) {
        let (targets, _) = assign.get_var_and_expr_list();
        return targets.iter().any(|target| target.syntax() == node);
    }
    LuaFuncStat::cast(parent).is_some_and(|func| {
        func.get_func_name()
            .is_some_and(|name| name.syntax() == node)
    })
}
