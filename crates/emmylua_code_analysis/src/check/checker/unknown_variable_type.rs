//! Report the first read of a local whose type is still unknown at that point.

use emmylua_parser::{LuaAssignStat, LuaAstNode, LuaComment, LuaExpr, LuaFuncStat, LuaSyntaxNode};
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
            if is_write(expr.syntax()) {
                continue;
            }

            // Only a completed query can distinguish unknown from incomplete inference.
            let ty = model.require_complete(|| model.type_of_expr_node(&expr));
            if !matches!(ty, Ok(LuaType::Unknown)) {
                continue;
            }
            // Annotations such as @cast also contain name expressions.
            if expr.ancestors::<LuaComment>().next().is_some() {
                continue;
            }
            reported.insert(id);
            context.add_diagnostic(
                code,
                range,
                t!(
                    "Cannot infer the type of local variable `%{name}`",
                    name = usage.name
                ),
            );
        }
    }
}

// Assigning to x is a write, but assigning to x.field still reads x.
fn is_write(node: &LuaSyntaxNode) -> bool {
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
