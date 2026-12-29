use crate::semantic_model::type_check::TypeCheckFailReason;
use crate::types::TypeShell;
use crate::{IndexInfo, OperatorDef};
use emmylua_parser::{LuaIndexKey, LuaTableExpr};

use super::prelude::*;

// Object annotations lose their fields when lowered to `table` or `table | nil`.
fn needs_rich_doc_type(ty: &LuaType) -> bool {
    match ty {
        LuaType::Unknown | LuaType::Table => true,
        LuaType::Union(union) => union
            .iter()
            .all(|part| matches!(part, LuaType::Table | LuaType::Nil)),
        _ => false,
    }
}

fn has_generic_result(shell: &TypeShell) -> bool {
    match shell {
        TypeShell::Generic(_) => true,
        TypeShell::Multi(slots) | TypeShell::Tuple(slots) => slots.iter().any(has_generic_result),
        TypeShell::Variadic(base) | TypeShell::Repeat(base) | TypeShell::Array(base) => {
            has_generic_result(base)
        }
        TypeShell::GenericInstance(instance) => instance.args.iter().any(has_generic_result),
        _ => false,
    }
}

#[derive(Default)]
struct ContextualFieldDocs {
    typ: Option<LuaSyntaxId>,
    generics: Vec<DocGenericParam>,
    params: Vec<(SmolStr, LuaSyntaxId, bool)>,
    returns: Option<Vec<LuaSyntaxId>>,
}

// Trailing names can share the last RHS syntax while referring to later results.
// A constructor or closure belongs to the declaration consuming its first result.
fn contextual_initializer_decl(facts: &FileFacts, value: LuaSyntaxId) -> Option<&Decl> {
    let decl = facts.decl_by_value_syntax(value)?;
    if decl.multi_return_index.unwrap_or(0) == 0 {
        return Some(decl);
    }
    facts.decls.iter().find(|decl| {
        decl.value_expr_syntax == Some(value) && decl.multi_return_index.unwrap_or(0) == 0
    })
}

fn allows_field_signature_fallback(signature: &Signature) -> bool {
    signature.docs.as_ref().is_none_or(|docs| {
        docs.param_types.is_empty()
            && docs.returns.is_empty()
            && docs.overloads.is_empty()
            && docs.return_overloads.is_empty()
            && docs.return_cast.is_none()
    })
}

/// A branch returning no values needs signature projection to supply missing slots
/// across all return paths.
fn contains_empty_return(ty: &LuaType) -> bool {
    ty.any_type(|ty| {
        let LuaType::Variadic(variadic) = ty else {
            return false;
        };
        matches!(variadic.as_ref(), VariadicType::Multi(slots) if slots.is_empty())
    })
}

fn widen_inferred_return(ty: LuaType) -> LuaType {
    match ty {
        LuaType::Union(union) => {
            LuaType::from_vec(union.iter().cloned().map(widen_inferred_return).collect())
        }
        LuaType::Variadic(variadic) => LuaType::Variadic(Rc::new(match variadic.as_ref() {
            VariadicType::Multi(types) => {
                VariadicType::Multi(types.iter().cloned().map(widen_inferred_return).collect())
            }
            VariadicType::Base(ty) => VariadicType::Base(widen_inferred_return(ty.clone())),
            VariadicType::Repeat(ty) => VariadicType::Repeat(widen_inferred_return(ty.clone())),
        })),
        other => infer::vm::widen_variadic_const(&other),
    }
}

impl<'db> SemanticModel<'db> {
    /// Constructor attributes for a type definition (`---@[constructor("init")]` from the `meta("Class")` factory).
    pub fn constructor_attribute_of_type(
        &self,
        type_def: &SemanticId,
    ) -> Option<ConstructorAttribute> {
        self.analysis()
            .constructor_attribute_of_type(type_def.clone())
    }
    /// A function's return type (doc annotation takes priority; otherwise scan function body returns).
    pub fn return_type(&self, closure_syntax: LuaSyntaxId) -> Option<LuaType> {
        let shell = self
            .analysis()
            .signature_return(self.view.file_id(), closure_syntax)?;
        let generic_names = self.signature_generic_names(closure_syntax);
        let mut ty = self
            .analysis()
            .type_shell_lua_in(self.view.file_id(), &shell, &generic_names);
        // Object annotations lower to broad `table` in TypeShell. Keep their
        // fields and index signatures when checking a function's return value.
        if needs_rich_doc_type(&ty)
            && let Some(docs) = self
                .file_facts()?
                .signature_by_closure(closure_syntax)?
                .docs
                .as_ref()
            && docs.returns.len() == 1
        {
            let rich = self.project_doc_type(self.file_id(), docs.returns[0], &[]);
            if !matches!(rich, LuaType::Unknown) {
                ty = rich;
            }
        }
        // `self` in method annotations is the receiver instance; concretize it by the owner type before return checks.
        if let Some(owner_ty) = self.method_owner_type(closure_syntax) {
            ty = infer::vm::replace_self_type(&ty, &owner_ty);
        }
        ty = type_eval::expand_alias_generic(self, &ty);
        (!matches!(ty, LuaType::Unknown)).then_some(ty)
    }
    /// Type of the `param_index`-th function parameter (`---@param` annotation + member field signature fallback).
    pub fn param_type(&self, closure_syntax: LuaSyntaxId, param_index: usize) -> Option<LuaType> {
        let shell = self
            .analysis()
            .param_type(self.view.file_id(), closure_syntax, param_index)?;
        let generic_names = self.signature_generic_names(closure_syntax);
        let ty = self
            .analysis()
            .type_shell_lua_in(self.view.file_id(), &shell, &generic_names);
        if !matches!(ty, LuaType::Unknown) {
            return Some(ty);
        }
        // For `function a.aaa(x)` without `---@param`, fill in from the function signature of the same-named field on the owner type.
        self.expected_member_param_for_closure(closure_syntax, param_index)
    }
    /// Generic parameter names from signature docs (`---@generic T`), used as the shell projection context.
    pub(crate) fn signature_generic_names(&self, closure_syntax: LuaSyntaxId) -> Vec<SmolStr> {
        let Some(signatures) = self.signatures() else {
            return Vec::new();
        };
        let Some(signature) = signatures
            .iter()
            .find(|sig| sig.closure_syntax == closure_syntax)
        else {
            return Vec::new();
        };
        signature
            .docs
            .as_ref()
            .map(|docs| docs.generic_params.iter().map(|g| g.name.clone()).collect())
            .unwrap_or_default()
    }
    /// Type of the module's exported value.
    pub fn type_of_module_export(&self) -> Option<LuaType> {
        let shell = self.analysis().module_export_type(self.view.file_id())?;
        Some(self.analysis().type_shell_lua(self.view.file_id(), &shell))
    }
    /// require module name -> module export type (cross-file, projected as `LuaType`).
    pub fn require_module_type(&self, module_name: &str) -> LuaType {
        let Some(module_file) = self
            .analysis()
            .module_file_from(module_name, self.view.file_id())
        else {
            return LuaType::Unknown;
        };
        let Some(facts) = self.file_facts_of(module_file) else {
            return LuaType::Unknown;
        };
        let exits = facts.resolved_module_returns(self.db(), module_file);
        let Some(config) = self.db().config() else {
            return LuaType::Unknown;
        };
        // A shell erases direct factory signatures. Project those exits
        // individually so distinct call results and nil can coexist.
        if exits.targets.iter().any(|target| matches!(target,
            ModuleExport::Expr { value_syntax } if facts.signature_by_closure(*value_syntax).is_some()
        )) {
            let mut types = Vec::with_capacity(exits.targets.len() + 1);
            for target in &exits.targets {
                if let ModuleExport::Expr { value_syntax } = target
                    && let Some(signature) = self.type_of_signature_in_file(module_file, *value_syntax)
                {
                    types.push(LuaType::DocFunction(Rc::new(signature)));
                    continue;
                }
                let shell = crate::semantic_db::query::module_return_type(
                    self.db(), module_file, config, facts, target, exits.targets.len() == 1
                ).first_result();
                if shell.is_unknown() {
                    return LuaType::Unknown;
                }
                types.push(self.analysis().type_shell_lua(module_file, &shell));
            }
            if exits.nullable {
                types.push(LuaType::Nil);
            }
            return LuaType::union_vec(types);
        }
        let shell = exits.export_type(self.db(), module_file, config, facts);
        self.analysis().type_shell_lua(module_file, &shell)
    }
    /// require module name -> module file id (consumed by require_module_visibility checks).
    pub fn module_file_of(&self, module_name: &str) -> Option<FileId> {
        self.analysis()
            .module_file_from(module_name, self.view.file_id())
    }
    // -- Type / member association --

    pub fn resolve_owner(&self, owner: &SemanticId) -> Option<SemanticId> {
        self.analysis().resolve_owner(owner.clone())
    }
    /// Canonical receiver identities, including associated runtime tables and module aliases.
    pub fn resolve_owner_ids(&self, owner: &SemanticId) -> Vec<crate::OwnerId> {
        self.analysis().resolve_owner_ids(owner)
    }
    pub(crate) fn resolve_owner_set(&self, owner: SemanticId) -> Vec<SemanticId> {
        if let Some(cached) = self.cache.borrow().resolve_owner_set.get(&owner) {
            return cached.clone();
        }
        let result = self.analysis().resolve_owner_set(owner.clone());
        self.cache
            .borrow_mut()
            .resolve_owner_set
            .insert(owner, result.clone());
        result
    }
    pub fn module_export(&self) -> Option<&'db ModuleExport> {
        self.view.module_export()
    }
    // -- Control flow --

    pub fn flow_tree(&self) -> Option<&'db FlowTree> {
        self.analysis().flow_tree(self.view.file_id())
    }
    // -- Convenience predicates --

    /// Type of an expression (VM inference; `Unknown` = no type / inference failed).
    pub fn type_of_expr(&self, expr_syntax: LuaSyntaxId) -> LuaType {
        self.type_of_expr_impl(expr_syntax)
    }
    pub(crate) fn type_of_expr_impl(&self, expr_syntax: LuaSyntaxId) -> LuaType {
        self.type_of_expr_cached(expr_syntax, || infer::infer_expr(self, expr_syntax))
    }
    /// Reuse a resolved node while keeping the ordinary query's cycle guard.
    pub(crate) fn type_of_expr_node(&self, expr: &LuaExpr) -> LuaType {
        self.type_of_expr_cached(expr.get_syntax_id(), || {
            infer::vm::infer_expr_node(self, expr.clone())
        })
    }
    fn type_of_expr_cached(
        &self,
        expr_syntax: LuaSyntaxId,
        infer: impl FnOnce() -> LuaType,
    ) -> LuaType {
        if self.is_cancelled() {
            return LuaType::Unknown;
        }
        let key = (self.view.file_id(), expr_syntax);
        {
            let cache = self.cache.borrow();
            if let Some(entry) = cache.expr_type.get(&key) {
                return entry
                    .get_inference_seed(&cache)
                    .cloned()
                    .unwrap_or(LuaType::Unknown);
            }
        }
        let _query = cache::QueryCacheScope::new(&self.cache);
        self.cache
            .borrow_mut()
            .expr_type
            .insert(key, cache::CacheEntry::InProgress);
        let revision = self.cache.borrow().revision();
        let ty = infer();
        let mut cache = self.cache.borrow_mut();
        let entry = cache::CacheEntry::finish(ty.clone(), cache.is_complete(revision));
        cache.expr_type.insert(key, entry);
        ty
    }
    /// Hover/display layer only: expands generic alias instances (`Pick<...>` -> `T[K]` structure).
    pub fn expand_alias_for_hover(&self, ty: &LuaType) -> LuaType {
        type_eval::expand_alias_generic(self, ty)
    }
    /// Hover/display layer only: evaluates conditional types (`A extends B ? X : Y`).
    pub fn eval_conditionals_for_hover(&self, ty: &LuaType) -> LuaType {
        type_eval::eval_conditionals(self, ty)
    }

    /// Whether a value of `source` can be used where `target` is expected.
    pub fn type_check(&self, source: &LuaType, target: &LuaType) -> bool {
        self.type_check_cached(source, target, false)
            .unwrap_or(false)
    }
    /// Precise subtype proof, including object fields and generic arguments.
    pub fn type_check_subtype(&self, source: &LuaType, target: &LuaType) -> bool {
        self.type_check_cached(source, target, true)
            .unwrap_or(false)
    }
    pub(super) fn type_check_cached(
        &self,
        source: &LuaType,
        target: &LuaType,
        subtype: bool,
    ) -> Option<bool> {
        let key = (self.file_id(), source.clone(), target.clone(), subtype);
        {
            let cache = self.cache.borrow();
            if let Some(entry) = cache.type_check.get(&key) {
                return entry.get_complete(&cache).copied();
            }
        }
        let _query = cache::QueryCacheScope::new(&self.cache);
        self.cache
            .borrow_mut()
            .type_check
            .insert(key.clone(), cache::CacheEntry::InProgress);
        let result = if subtype {
            type_check::check_type_subtype(self, source, target)
        } else {
            type_check::check_type(self, source, target)
        };
        let result = match result {
            Ok(()) => Some(true),
            Err(err) if err.is_type_not_match() => Some(false),
            Err(_) => None,
        };
        let mut cache = self.cache.borrow_mut();
        if result.is_none() {
            cache.mark_incomplete();
        }
        // Comparison outcomes carry their own completeness. An unfinished
        // alternative does not invalidate a proof from another alternative.
        cache.type_check.insert(
            key,
            cache::CacheEntry::finish(result.unwrap_or(false), result.is_some()),
        );
        result
    }

    /// Index signatures of `typ` whose key type accepts `key_type`.
    pub fn applicable_index_infos(
        &self,
        typ: &LuaType,
        key_type: &LuaType,
    ) -> Result<Vec<IndexInfo>, TypeCheckFailReason> {
        let _query = cache::QueryCacheScope::new(&self.cache);
        let revision = self.cache.borrow().revision();
        let infos = self.index_infos(typ);
        {
            let cache = self.cache.borrow();
            if cache.evaluation_exhausted {
                return Err(TypeCheckFailReason::TooComplex);
            }
            if !cache.is_complete(revision) {
                return Err(TypeCheckFailReason::Unresolved);
            }
        }
        // 收集必须完整, 每个比较是否已有确定结论则由类型检查器判断.
        infos
            .into_iter()
            .filter_map(
                |info| match self.type_check_cached(key_type, &info.key_type, false) {
                    Some(true) => Some(Ok(info)),
                    Some(false) => None,
                    None => Some(Err(if self.cache.borrow().evaluation_exhausted {
                        TypeCheckFailReason::TooComplex
                    } else {
                        TypeCheckFailReason::Unresolved
                    })),
                },
            )
            .collect()
    }

    /// Multi-value expression list types (mirrors old `infer_expr_list_types`; trailing multi-returns expand according to var_count).
    pub fn infer_expr_list_types(
        &self,
        exprs: &[LuaExpr],
        var_count: Option<usize>,
    ) -> Vec<(LuaType, rowan::TextRange)> {
        infer::infer_expr_list_types(self, exprs, var_count)
    }
    /// Project explicit return contracts, or infer unannotated returns using flow at each return site.
    pub(crate) fn signature_return_type(
        &self,
        file_id: FileId,
        closure_syntax: LuaSyntaxId,
        signature: &Signature,
        generic_names: &[SmolStr],
    ) -> LuaType {
        // Explicit return contracts, including those in overloads and casts, take precedence.
        if signature.docs.as_ref().is_none_or(|docs| {
            docs.returns.is_empty()
                && docs.return_overloads.is_empty()
                && docs.overloads.is_empty()
                && docs.return_cast.is_none()
        }) {
            let model = self.model_for(file_id);
            let inferred = infer::closure_return_lua(&model, closure_syntax);
            if !matches!(inferred, LuaType::Unknown | LuaType::Any)
                && !contains_empty_return(&inferred)
            {
                return widen_inferred_return(inferred);
            }
        }
        let return_shells = self
            .analysis()
            .signature_returns(file_id, closure_syntax)
            .unwrap_or_default();
        let mut ret = if return_shells.len() > 1 {
            LuaType::Variadic(Rc::new(VariadicType::Multi(
                return_shells
                    .iter()
                    .map(|shell| {
                        self.analysis()
                            .type_shell_lua_in(file_id, shell, generic_names)
                    })
                    .collect(),
            )))
        } else if let Some(shell) = return_shells.first() {
            self.analysis()
                .type_shell_lua_in(file_id, shell, generic_names)
        } else {
            LuaType::Unknown
        };
        // Conditional types cannot be expressed by TypeShell; whenever the return type contains `Conditional`, prefer
        // rich projection to avoid `Test<T extends ...>` being downgraded to `Test<unknown>` by shell.
        if let Some(docs) = signature.docs.as_ref()
            && docs.returns.len() == 1
        {
            let rich = self.project_doc_type(file_id, docs.returns[0], &[]);
            if !matches!(rich, LuaType::Unknown)
                && rich.any_type(|ty| matches!(ty, LuaType::Conditional(_)))
            {
                ret = rich;
            }
        }
        // Rich projection fallback: structures like `T[K]` / mapped may be Unknown at the TypeShell layer.
        if matches!(ret, LuaType::Unknown)
            && let Some(docs) = signature.docs.as_ref()
            && docs.returns.len() == 1
        {
            let rich = self.project_doc_type(file_id, docs.returns[0], &[]);
            if !matches!(rich, LuaType::Unknown) {
                ret = rich;
            }
        }
        // Shell results can retain a forwarded call's generic without binding it.
        // Complete that inferred return with the VM, while keeping declared contracts.
        if signature.docs.as_ref().is_none_or(|docs| {
            docs.returns.is_empty()
                && docs.return_overloads.is_empty()
                && docs.overloads.is_empty()
                && docs.return_cast.is_none()
        }) && return_shells.iter().any(has_generic_result)
        {
            let inferred = infer::closure_return_lua(&self.model_for(file_id), closure_syntax);
            if !matches!(inferred, LuaType::Unknown | LuaType::Any) {
                ret = inferred;
            }
        }
        // `self` in method annotations is the receiver instance; concretize the signature return type by the method owner.
        if signature.is_method
            && let Some(owner_ty) = self.method_owner_type(closure_syntax)
        {
            ret = infer::vm::replace_self_type(&ret, &owner_ty);
        }
        ret
    }
    /// Use the same call-operator signature for inference and diagnostics.
    pub(crate) fn call_operator_type(&self, file_id: FileId, op: &OperatorDef) -> LuaFunctionType {
        let params = op
            .params
            .iter()
            .map(|syntax| {
                (
                    String::new(),
                    Some(self.project_doc_type(file_id, *syntax, &[])),
                )
            })
            .collect::<Vec<_>>();
        let is_variadic = params
            .last()
            .is_some_and(|(_, ty)| matches!(ty, Some(LuaType::Variadic(_))));
        LuaFunctionType::new(
            AsyncState::None,
            false,
            is_variadic,
            params,
            self.project_doc_type(file_id, op.returns, &[]),
            None,
        )
    }

    /// Locate the value represented by a closure and its transparent parentheses.
    fn contextual_closure_value(
        &self,
        file_id: FileId,
        closure_syntax: LuaSyntaxId,
    ) -> Option<LuaExpr> {
        let tree = self.syntax_tree_of(file_id)?;
        let mut value = LuaExpr::cast(closure_syntax.to_node_from_root(&tree.get_red_root())?)?;
        while let Some(LuaExpr::ParenExpr(parent)) = value.syntax().parent().and_then(LuaExpr::cast)
        {
            value = LuaExpr::ParenExpr(parent);
        }
        Some(value)
    }

    /// Collect docs only from the field whose value is this closure, possibly wrapped in parentheses.
    fn contextual_field_docs(
        &self,
        file_id: FileId,
        closure_syntax: LuaSyntaxId,
    ) -> Option<ContextualFieldDocs> {
        let value = self.contextual_closure_value(file_id, closure_syntax)?;
        let field = value.syntax().parent().and_then(LuaTableField::cast)?;
        let mut docs = ContextualFieldDocs::default();
        for comment in field.get_comments() {
            for tag in comment.get_doc_tags() {
                match tag {
                    LuaDocTag::Type(type_tag) => {
                        if let Some(typ) = type_tag.get_type_list().next() {
                            docs.typ = Some(typ.get_syntax_id());
                        }
                    }
                    LuaDocTag::Generic(generic) => {
                        docs.generics
                            .extend(crate::semantic_db::facts::collect_generics(
                                generic.get_generic_decl_list(),
                            ))
                    }
                    LuaDocTag::Param(param) => {
                        if let Some(name) = param
                            .get_name_token()
                            .map(|token| SmolStr::from(token.get_name_text()))
                            .or_else(|| param.is_vararg().then(|| SmolStr::new("...")))
                            && let Some(typ) = param.get_type()
                        {
                            docs.params
                                .push((name, typ.get_syntax_id(), param.is_nullable()));
                        }
                    }
                    LuaDocTag::Return(return_tag) => docs
                        .returns
                        .get_or_insert_with(Vec::new)
                        .extend(return_tag.get_types().map(|typ| typ.get_syntax_id())),
                    _ => {}
                }
            }
        }
        Some(docs)
    }

    /// Preserve field-local generic metadata when its docs are not on the closure signature.
    fn contextual_signature_generics(
        &self,
        file_id: FileId,
        signature: &Signature,
    ) -> Vec<GenericTpl> {
        let mut params = signature
            .docs
            .as_ref()
            .map(|docs| docs.generic_params.clone())
            .unwrap_or_default();
        // A collected parameter/return contract owns its existing generic scope.
        // When field docs supply that contract, retain their additional binders.
        if (params.is_empty() || allows_field_signature_fallback(signature))
            && let Some(docs) = self.contextual_field_docs(file_id, signature.closure_syntax)
        {
            for generic in docs.generics {
                if !params.iter().any(|param| param.name == generic.name) {
                    params.push(generic);
                }
            }
        }
        // Allocate IDs once so appended binders cannot alias collected ones.
        self.generic_tpls_with_metadata(file_id, &params)
    }

    /// Function signature (by closure syntax location) -> structured function type (`DocFunction`).
    pub fn type_of_signature(&self, closure_syntax: LuaSyntaxId) -> Option<LuaFunctionType> {
        let signature = self.file_facts()?.signature_by_closure(closure_syntax)?;
        // `---@generic T: Base` -> unified projection context + GenericTpl list (including constraints/defaults).
        let generic_params = self.contextual_signature_generics(self.file_id(), signature);
        let nullable_params: Vec<SmolStr> = signature
            .docs
            .as_ref()
            .map(|docs| docs.nullable_params.clone())
            .unwrap_or_default();
        let mut params = Vec::new();
        for (index, name) in signature.param_names.iter().enumerate() {
            let mut ty = self
                .param_type(closure_syntax, index)
                .unwrap_or(LuaType::Unknown);
            if needs_rich_doc_type(&ty)
                && let Some(docs) = signature.docs.as_ref()
                && let Some((_, syntax)) = docs
                    .param_types
                    .iter()
                    .find(|(param_name, _)| param_name == name)
            {
                let rich = self.project_doc_type(self.file_id(), *syntax, &[]);
                if !matches!(rich, LuaType::Unknown) {
                    ty = rich;
                }
            }
            // `function a.aaa(x)`: if this closure implements a member and the owner type has
            // a same-named field with a function type, use the field signature to fill in missing `---@param` types.
            if matches!(ty, LuaType::Unknown)
                && let Some(expected_param_ty) =
                    self.expected_member_param_for_closure(closure_syntax, index)
            {
                ty = expected_param_ty;
            }
            // Rich object projection keeps names; restore the function's generic scope.
            ty = infer::vm::bind_signature_generics(&ty, &generic_params);
            ty = type_eval::expand_alias_generic(self, &ty);
            // Do not evaluate conditional types here: before function generics are substituted, `T extends ...` would incorrectly take the false branch.
            // Call sites/diagnostics should call `eval_conditionals` after bindings are substituted.
            if nullable_params.iter().any(|n| n == name) {
                ty = LuaType::make_nullable(ty);
            }
            params.push((name.to_string(), Some(ty)));
        }
        // `function M:event_on(...)` only has unpacked `...`, but `---@overload` / class fields give concrete slots.
        // Here overload function types project `...` into Variadic(Multi(...)) so `local a,b,c = ...` can take slots.
        if signature.is_variadic {
            let overload_funcs: Vec<LuaFunctionType> = if let Some(docs) = signature.docs.as_ref()
                && !docs.overloads.is_empty()
            {
                docs.overloads
                    .iter()
                    .filter_map(|syntax| {
                        match self.project_doc_type(self.view.file_id(), *syntax, &[]) {
                            LuaType::DocFunction(fun) => Some(fun.as_ref().clone()),
                            _ => None,
                        }
                    })
                    .collect()
            } else {
                self.expected_member_signatures_for_closure(closure_syntax)
                    .unwrap_or_default()
            };
            if !overload_funcs.is_empty() {
                let has_self = overload_funcs.iter().any(|fun| {
                    fun.get_params().first().is_some_and(|(name, ty)| {
                        name == "self" || matches!(ty, Some(LuaType::SelfInfer))
                    })
                });
                let param_start = usize::from(has_self);
                let max_len = overload_funcs
                    .iter()
                    .map(|fun| fun.get_params().len().saturating_sub(param_start))
                    .max()
                    .unwrap_or(0);
                let mut slots = Vec::new();
                for slot in 0..max_len {
                    let mut parts = Vec::new();
                    for fun in &overload_funcs {
                        if let Some((_, Some(ty))) = fun.get_params().get(param_start + slot) {
                            let ty = type_eval::expand_alias_generic(self, ty);
                            let ty = if ty.any_type(|t| matches!(t, LuaType::Any)) {
                                LuaType::Any
                            } else {
                                ty
                            };
                            if !parts.contains(&ty) {
                                parts.push(ty);
                            }
                        }
                    }
                    // Unions containing any, such as `any[] | any`, should collapse to any directly.
                    if parts.iter().any(|ty| matches!(ty, LuaType::Any)) {
                        parts = vec![LuaType::Any];
                    }
                    slots.push(LuaType::from_vec(parts));
                }
                if let Some((_, ty)) = params.iter_mut().find(|(name, _)| name == "...") {
                    *ty = Some(LuaType::Variadic(Rc::new(VariadicType::Multi(slots))));
                }
            }
        }
        let generic_names: Vec<SmolStr> = generic_params
            .iter()
            .map(|param| SmolStr::new(param.get_name()))
            .collect();
        let mut ret = self.signature_return_type(
            self.view.file_id(),
            closure_syntax,
            signature,
            &generic_names,
        );
        ret = type_eval::expand_alias_generic(self, &ret);
        // Without an explicit `---@return`, keep the return type declared by the member on the owner type.
        // This keeps member docs like class field `---@field f fun(): never` effective on the implementation function's return.
        if matches!(ret, LuaType::Unknown)
            && signature.docs.is_none()
            && let Some(expected_fun) = self.expected_member_signature_for_closure(closure_syntax)
        {
            ret = expected_fun.get_ret().clone();
        }
        if matches!(ret, LuaType::Unknown) && signature.docs.is_none() {
            let inferred = infer::closure_return_lua(self, closure_syntax);
            if !matches!(inferred, LuaType::Unknown | LuaType::Any) {
                ret = inferred;
            }
        }
        let is_variadic = signature.is_variadic;
        // `---@async` -> AsyncState::Async (consumed by await_in_sync checks).
        let async_state = signature
            .docs
            .as_ref()
            .map(|docs| {
                if docs.is_async {
                    AsyncState::Async
                } else {
                    AsyncState::None
                }
            })
            .unwrap_or(AsyncState::None);
        Some(LuaFunctionType::new(
            async_state,
            signature.is_method,
            is_variadic,
            params,
            ret,
            Some(generic_params),
        ))
    }
    /// Instance type of the owner that a method closure belongs to (the `self` type).
    /// Consistent with `method_self_return_shell`: if the method owner is a runtime declaration
    /// and that declaration has an attached `---@class/@enum` type definition (same owner_syntax), use the type definition.
    /// Finds the owning method closure from the implicit `self` parameter declaration.
    pub(crate) fn method_closure_for_self_decl(&self, decl: &Decl) -> Option<LuaSyntaxId> {
        let closure_syntax = decl.owner_syntax?;
        let facts = self.file_facts()?;
        let signature = facts.signature_by_closure(closure_syntax)?;
        if signature.is_method {
            Some(closure_syntax)
        } else {
            None
        }
    }
    pub(crate) fn method_owner_type(&self, closure_syntax: LuaSyntaxId) -> Option<LuaType> {
        let facts = self.file_facts()?;
        let member = facts.member_by_value_syntax(closure_syntax)?;
        let owner = member.owner.clone();
        let (owner_ty, owner_value) = match &owner {
            SemanticId::Decl(decl) => (
                self.type_of_decl(&SemanticId::Decl(decl.clone()))?,
                owner.clone(),
            ),
            SemanticId::TypeDef(def) => {
                let id = match &def.scope {
                    TypeScope::Global => LuaTypeDeclId::global(&def.full_name),
                    TypeScope::Internal(workspace_id) => {
                        LuaTypeDeclId::internal(*workspace_id, &def.full_name)
                    }
                    TypeScope::File(file_id) => LuaTypeDeclId::file(*file_id, &def.full_name),
                };
                let def = self.type_def_of(&id)?;
                (self.type_def_ref(&def), owner.clone())
            }
            SemanticId::Name(name) => {
                let resolved = self.resolve_owner(&SemanticId::Name(name.clone()))?;
                let ty = match &resolved {
                    SemanticId::Decl(decl) => self.type_of_decl(&SemanticId::Decl(decl.clone()))?,
                    SemanticId::TypeDef(def) => {
                        let id = match &def.scope {
                            TypeScope::Global => LuaTypeDeclId::global(&def.full_name),
                            TypeScope::Internal(workspace_id) => {
                                LuaTypeDeclId::internal(*workspace_id, &def.full_name)
                            }
                            TypeScope::File(file_id) => {
                                LuaTypeDeclId::file(*file_id, &def.full_name)
                            }
                        };
                        let def = self.type_def_of(&id)?;
                        self.type_def_ref(&def)
                    }
                    _ => return None,
                };
                (ty, resolved)
            }
            _ => return None,
        };
        let owner_ty = if let SemanticId::Decl(decl_id) = &owner_value {
            if let Some(facts) = self.file_facts_of(decl_id.file_id)
                && let Some(decl) = facts.decl_by_id(&SemanticId::Decl(decl_id.clone()))
                && let Some(def) = facts
                    .type_defs
                    .iter()
                    .find(|def| def.owner_syntax.is_some() && def.owner_syntax == decl.owner_syntax)
            {
                self.type_def_ref(def)
            } else {
                owner_ty
            }
        } else {
            owner_ty
        };
        Some(owner_ty)
    }
    /// The declared type at a member path (`L.out`): the root name's declared type, walked
    /// through the path's keys. Read without flow, since a closure stored in a field must fit
    /// the field's declared type, not the value an initializer narrowed it to (`{ to = nil }`).
    fn declared_path_type(&self, path: &LuaIndexExpr) -> Option<LuaType> {
        let mut keys = Vec::new();
        let mut expr = LuaExpr::IndexExpr(path.clone());
        let root = loop {
            match expr {
                LuaExpr::IndexExpr(index) => {
                    keys.push(match index.get_index_key()? {
                        LuaIndexKey::Name(name) => SmolStr::new(name.get_name_text()),
                        LuaIndexKey::String(string) => SmolStr::new(string.get_value()),
                        _ => return None,
                    });
                    expr = index.get_prefix_expr()?;
                }
                LuaExpr::NameExpr(name) => break name,
                _ => return None,
            }
        };
        let mut ty = self.type_of_decl(&self.resolve_name(root.get_position())?)?;
        for key in keys.into_iter().rev() {
            let infos = member::member_infos_with_key_mode(
                self,
                &ty,
                &LuaMemberKey::Name(key),
                member::MemberCollectMode::Effective,
            );
            ty = LuaType::from_vec(infos.into_iter().map(|info| info.typ).collect());
            if ty.is_unknown() {
                return None;
            }
        }
        Some(ty)
    }
    /// The prefix `a.b` of a closure stored at a nested path: `function a.b.f()`,
    /// `function a.b:m()` or `a.b.f = function() end`.
    fn nested_member_prefix(&self, closure_syntax: LuaSyntaxId) -> Option<LuaIndexExpr> {
        let root = self.syntax_tree()?.get_red_root();
        let closure = closure_syntax.to_node_from_root(&root)?;
        let parent = closure.parent()?;
        let target = if let Some(func_stat) = emmylua_parser::LuaFuncStat::cast(parent.clone()) {
            func_stat.get_func_name()?
        } else {
            let assign = LuaAssignStat::cast(parent)?;
            let (vars, values) = assign.get_var_and_expr_list();
            let index = values.iter().position(|value| value.syntax() == &closure)?;
            vars.into_iter().nth(index)?
        };
        let emmylua_parser::LuaVarExpr::IndexExpr(name) = target else {
            return None;
        };
        match name.get_prefix_expr()? {
            LuaExpr::IndexExpr(prefix) => Some(prefix),
            _ => None,
        }
    }
    /// If the closure is a member implementation like `function a.aaa(...)`, return the function signature of the same-named field on the owner type.
    /// Used to fill in parameter types from field declarations when `---@param` is absent.
    pub(crate) fn expected_member_param_for_closure(
        &self,
        closure_syntax: LuaSyntaxId,
        param_index: usize,
    ) -> Option<LuaType> {
        let signature = self.file_facts()?.signature_by_closure(closure_syntax)?;
        let expected_signatures = self.expected_member_signatures_for_closure(closure_syntax)?;
        // Project explicit docs in their function's generic scope before using
        // an available callback contract, including when the doc says unknown.
        // Use the same first signature annotation as signature type projection.
        if !expected_signatures.is_empty()
            && let Some(name) = signature.param_names.get(param_index)
            && let Some(docs) = signature.docs.as_ref()
            && let Some((_, syntax)) = docs
                .param_types
                .iter()
                .find(|(param_name, _)| param_name == name)
        {
            let generics = self.contextual_signature_generics(self.file_id(), signature);
            let ty = infer::vm::bind_signature_generics(
                &self.project_doc_type(self.file_id(), *syntax, &[]),
                &generics,
            );
            return Some(if docs.nullable_params.contains(name) {
                LuaType::from_vec(vec![ty, LuaType::Nil])
            } else {
                ty
            });
        }
        // Explicit docs override an available contextual contract. Without such
        // a contract, field-level annotations follow table_field_signature_override.
        // Table-field docs are not necessarily attached to the closure's
        // signature. Their explicit @param still takes precedence over context.
        let field_docs = self.contextual_field_docs(self.file_id(), closure_syntax);
        if let Some(name) = signature.param_names.get(param_index)
            && let Some(docs) = &field_docs
            && let Some((_, syntax, nullable)) = docs
                .params
                .iter()
                .rev()
                .find(|(param_name, _, _)| param_name == name)
        {
            let generics = self.contextual_signature_generics(self.file_id(), signature);
            let ty = infer::vm::bind_signature_generics(
                &self.project_doc_type(self.file_id(), *syntax, &[]),
                &generics,
            );
            return Some(if *nullable {
                LuaType::from_vec(vec![ty, LuaType::Nil])
            } else {
                ty
            });
        }
        if expected_signatures.is_empty() && field_docs.is_some_and(|docs| docs.typ.is_some()) {
            // Preserve the unconstrained formal of an explicitly non-callable
            // field, without borrowing parameters from its enclosing owner.
            return Some(LuaType::Any);
        }
        let is_method = signature.is_method;
        let mut types = Vec::new();
        for expected_fun in expected_signatures {
            let has_self_in_expected = expected_fun
                .get_params()
                .first()
                .is_some_and(|(name, ty)| name == "self" || matches!(ty, Some(LuaType::SelfInfer)));
            // `:` methods don't write the implicit self in source, while `---@field` function types usually list self as the first parameter.
            // When inferring implementation function parameters, skip that self parameter.
            let expected_index = if is_method && has_self_in_expected {
                param_index + 1
            } else {
                param_index
            };
            if let Some(ty) = expected_fun
                .get_params()
                .get(expected_index)
                .and_then(|(_, ty)| ty.as_ref())
            {
                let ty = match ty {
                    LuaType::Generic(_)
                    | LuaType::Call(_)
                    | LuaType::Conditional(_)
                    | LuaType::Mapped(_) => {
                        type_eval::expand_alias_head(self, ty).unwrap_or_else(|| ty.clone())
                    }
                    _ => ty.clone(),
                };
                if !types.contains(&ty) {
                    types.push(ty);
                }
            }
        }
        if types.is_empty() {
            None
        } else {
            Some(LuaType::from_vec(types))
        }
    }
    /// If the closure is a member implementation like `function a.aaa(...)`, return the function signature of the same-named field on the owner type.
    /// Used to fill in parameter types from field declarations when `---@param` is absent.
    pub(crate) fn expected_member_signature_for_closure(
        &self,
        closure_syntax: LuaSyntaxId,
    ) -> Option<LuaFunctionType> {
        self.expected_member_signatures_for_closure(closure_syntax)?
            .into_iter()
            .next()
    }
    /// Returns all usable function signatures for this member implementation:
    /// - `---@overload` as the overload set;
    /// - repeated `---@field` (non-overload) follows old semantics where the last one overrides previous ones;
    /// - a normal single field uses that field's signature directly.
    pub(crate) fn expected_member_signatures_for_closure(
        &self,
        closure_syntax: LuaSyntaxId,
    ) -> Option<Vec<LuaFunctionType>> {
        let facts = self.file_facts()?;
        let member_file = self.view.file_id();
        let value_syntax = self
            .contextual_closure_value(member_file, closure_syntax)?
            .get_syntax_id();
        // An annotated function initializer has no member owner. Read its
        // declared contract directly, without inferring the closure itself.
        if let Some(decl) = contextual_initializer_decl(facts, value_syntax)
            && let Some(doc_syntax) = decl.doc_type_syntax
        {
            let ty = self.project_doc_type(member_file, doc_syntax, &[]);
            let signatures = self.contextual_callback_signatures(&ty);
            if !signatures.is_empty() {
                return Some(signatures);
            }
        }
        let member = facts
            .members
            .iter()
            .find(|member| member.value_syntax == Some(value_syntax))?;
        // 0. Inline `---@type` on a table field (`{ ---@type test A = function(a, b) ... }`) directly gives the function type.
        if let Some(doc_syntax) = member.doc_type_syntax {
            let doc_ty = self.project_doc_type(member_file, doc_syntax, &[]);
            let docs_out = self.contextual_callback_signatures(&doc_ty);
            // Facts may carry an enclosing field's annotation. Only the closure's
            // own field type excludes outer context when it is non-callable.
            if !docs_out.is_empty()
                || self
                    .contextual_field_docs(member_file, closure_syntax)
                    .is_some_and(|docs| docs.typ == Some(doc_syntax))
            {
                return Some(docs_out);
            }
        }
        // 1. `---@overload` on the function's own doc: each overload is an independent candidate.
        if let Some(signature) = facts.signature_by_closure(closure_syntax)
            && let Some(docs) = signature.docs.as_ref()
            && !docs.overloads.is_empty()
        {
            let mut out = Vec::new();
            for syntax in &docs.overloads {
                if let LuaType::DocFunction(fun) = self.project_doc_type(member_file, *syntax, &[])
                {
                    out.push(fun.as_ref().clone());
                }
            }
            if !out.is_empty() {
                return Some(out);
            }
        }

        let owner = member.owner.clone();
        let key = member.key.clone();

        let owner_ty = match &owner {
            SemanticId::Decl(decl) => {
                let mut owner_ty = self.type_of_decl(&SemanticId::Decl(decl.clone()))?;
                // `---@class ClosureTest` + `local Test`: differently named locals should also be associated with the class definition,
                // otherwise `function Test:e` cannot fill parameter types from class fields.
                if !matches!(
                    owner_ty,
                    LuaType::Ref(_) | LuaType::Def(_) | LuaType::Generic(_)
                ) && let Some(facts) = self.file_facts_of(decl.file_id)
                    && let Some(decl_info) = facts.decl_by_id(&SemanticId::Decl(decl.clone()))
                    && let Some(def) = decl_info
                        .owner_syntax
                        .and_then(|syntax| facts.type_def_by_owner_syntax(syntax))
                {
                    owner_ty = self.type_def_ref(def);
                }
                owner_ty
            }
            SemanticId::TypeDef(def) => {
                let id = match &def.scope {
                    TypeScope::Global => LuaTypeDeclId::global(&def.full_name),
                    TypeScope::Internal(workspace_id) => {
                        LuaTypeDeclId::internal(*workspace_id, &def.full_name)
                    }
                    TypeScope::File(file_id) => LuaTypeDeclId::file(*file_id, &def.full_name),
                };
                let def = self.type_def_of(&id)?;
                self.type_def_ref(&def)
            }
            SemanticId::Name(name) => {
                let owner_id = SemanticId::Name(name.clone());
                match self.resolve_owner(&owner_id) {
                    Some(SemanticId::Decl(decl)) => self.type_of_decl(&SemanticId::Decl(decl))?,
                    Some(SemanticId::TypeDef(def)) => {
                        let id = match &def.scope {
                            TypeScope::Global => LuaTypeDeclId::global(&def.full_name),
                            TypeScope::Internal(workspace_id) => {
                                LuaTypeDeclId::internal(*workspace_id, &def.full_name)
                            }
                            TypeScope::File(file_id) => {
                                LuaTypeDeclId::file(*file_id, &def.full_name)
                            }
                        };
                        let def = self.type_def_of(&id)?;
                        self.type_def_ref(&def)
                    }
                    _ => return None,
                }
            }
            SemanticId::Member(table_key) => {
                let tree = self.syntax_tree_of(member_file)?;
                let table = [
                    LuaSyntaxKind::TableArrayExpr,
                    LuaSyntaxKind::TableObjectExpr,
                ]
                .into_iter()
                .find_map(|kind| {
                    LuaSyntaxId::new(kind.into(), table_key.key_range)
                        .to_node_from_root(&tree.get_red_root())
                        .and_then(LuaTableExpr::cast)
                })?;
                self.contextual_constructor_type(&table)?
            }

            _ => return None,
        };
        // `L.out.to = function(line)` / `function L.out.to(line)`: the member is flattened onto `L`,
        // but its field is declared on `L.out`.
        let owner_ty = self
            .nested_member_prefix(closure_syntax)
            .and_then(|prefix| self.declared_path_type(&prefix))
            .unwrap_or(owner_ty);

        let infos = if let Some((_, writes)) = self.directional_member_views(&owner_ty, &key) {
            writes
        } else {
            member::member_infos_with_key_mode(
                self,
                &owner_ty,
                &key,
                member::MemberCollectMode::Effective,
            )
        };
        let mut out = Vec::new();
        for info in &infos {
            out.extend(self.contextual_callback_signatures(&info.typ));
        }
        // A dictionary or array's value contract is not an enumerated named member.
        // Use its declared value type, not an indexed read (which may add nil).
        if out.is_empty()
            && let Some(value) = self.contextual_table_value(&owner_ty, &key)
        {
            out.extend(self.contextual_callback_signatures(&value));
        }
        // Repeated `@field` non-overload: the last one overrides previous ones (expected by the third test case).
        if out.len() > 1 {
            out = vec![out.pop()?];
        }
        Some(out)
    }
    /// Recover the value contract of a nested constructor without inferring its contents.
    fn contextual_constructor_type(&self, table: &LuaTableExpr) -> Option<LuaType> {
        let facts = self.file_facts()?;
        // Parentheses preserve the constructor's value contract. Its surrounding
        // initializer/assignment records the outer expression's syntax range.
        let mut value = LuaExpr::TableExpr(table.clone());
        while let Some(parent) = value.get_parent::<LuaExpr>()
            && matches!(parent, LuaExpr::ParenExpr(_))
        {
            value = parent;
        }
        if let Some(decl) = contextual_initializer_decl(facts, value.get_syntax_id()) {
            return self.type_of_decl(&decl.id);
        }
        if let Some(doc) = facts
            .member_by_value_syntax(value.get_syntax_id())
            .and_then(|member| member.doc_type_syntax)
        {
            return Some(self.project_doc_type(self.file_id(), doc, &[]));
        }
        if let Some(assign) = value.get_parent::<LuaAssignStat>() {
            let (targets, values) = assign.get_var_and_expr_list();
            let position = values
                .iter()
                .position(|expr| expr.get_range() == value.get_range())?;
            let target = targets.get(position)?.to_expr();
            let typ = if let LuaExpr::IndexExpr(index) = &target {
                self.dictionary_index_type(index, false)
                    .unwrap_or_else(|| self.type_of_expr(target.get_syntax_id()))
            } else {
                self.type_of_expr(target.get_syntax_id())
            };
            return (!matches!(
                typ,
                LuaType::TableConst(_) | LuaType::Unknown | LuaType::Any
            ))
            .then_some(typ);
        }
        // Recursion always moves to an enclosing table, so it cannot cycle.
        let field = value.get_parent::<LuaTableField>()?;
        let outer = field.get_parent::<LuaTableExpr>()?;
        let owner = self.contextual_constructor_type(&outer)?;
        let owner = match self.contextual_alias_target(&owner) {
            LuaType::Union(union) => {
                let mut alternatives = union.iter().filter(|ty| !ty.is_nil());
                let owner = alternatives.next()?.clone();
                if alternatives.next().is_some() {
                    return None;
                }
                owner
            }
            owner => owner,
        };
        let key_type = match field.get_field_key()? {
            LuaIndexKey::Name(name) => {
                LuaType::StringConst(SmolStr::new(name.get_name_text()).into())
            }
            LuaIndexKey::String(value) => {
                LuaType::StringConst(SmolStr::new(value.get_value()).into())
            }
            // LuaJIT ULL tokens within i64 range parse as Int; the parser
            // produces Uint only after signed overflow, outside this key domain.
            LuaIndexKey::Integer(value) => match value.get_number_value() {
                NumberResult::Int(value) => LuaType::IntegerConst(value),
                _ => return None,
            },
            LuaIndexKey::Idx(index) => LuaType::IntegerConst(index as i64),
            LuaIndexKey::Expr(expr) => {
                if let LuaExpr::IndexExpr(index) = &expr
                    && matches!(index.get_index_key(), Some(LuaIndexKey::Integer(value))
                        if matches!(value.get_number_value(), NumberResult::Uint(_)))
                {
                    return None;
                }
                let ty = self.type_of_expr_at(expr.get_syntax_id(), expr.get_position());
                if matches!(ty, LuaType::Unknown)
                    && let LuaExpr::IndexExpr(index) = &expr
                    && let Some(ty) = self.contextual_index_key_type(index)
                {
                    ty
                } else {
                    ty
                }
            }
        };
        let key = match &key_type {
            LuaType::StringConst(value) | LuaType::DocStringConst(value) => {
                Some(LuaMemberKey::Name(value.as_ref().clone()))
            }
            LuaType::IntegerConst(value) | LuaType::DocIntegerConst(value) => {
                Some(LuaMemberKey::Integer(*value))
            }
            _ => None,
        };
        if let Some(key) = key
            && let Some(typ) = self.member_type(&owner, &key)
        {
            return Some(typ);
        }
        self.contextual_table_value_by_key_type(&owner, &key_type)
    }

    /// Recover a computed key's declared index value when its ordinary read is unknown.
    fn contextual_index_key_type(&self, index: &LuaIndexExpr) -> Option<LuaType> {
        let key = match index.get_index_key()? {
            LuaIndexKey::Name(name) => LuaMemberKey::Name(name.get_name_text().into()),
            LuaIndexKey::String(value) => LuaMemberKey::Name(value.get_value().into()),
            LuaIndexKey::Integer(value) => match value.get_number_value() {
                NumberResult::Int(value) => LuaMemberKey::Integer(value),
                NumberResult::Uint(value) => LuaMemberKey::Integer(i64::try_from(value).ok()?),
                _ => return None,
            },
            _ => return None,
        };
        let prefix = index.get_prefix_expr()?;
        let _query = cache::QueryCacheScope::new(&self.cache);
        let revision = self.cache.borrow().revision();
        let owner = self.type_of_expr_at(prefix.get_syntax_id(), index.get_position());
        let value = self.contextual_table_value(&owner, &key)?;
        let cache = self.cache.borrow();
        // A provisional key type cannot establish a callback contract.
        (!cache.evaluation_exhausted && cache.is_complete(revision)).then_some(value)
    }

    /// Resolve callback aliases using the shared cycle and evaluation limits.
    fn contextual_alias_target(&self, ty: &LuaType) -> LuaType {
        type_eval::expand_alias_branches(self, ty).unwrap_or_else(|| ty.clone())
    }

    fn contextual_callback_signatures(&self, ty: &LuaType) -> Vec<LuaFunctionType> {
        let ty = self.contextual_alias_target(ty);
        // Alias expansion already visited the outer union and each branch.
        match ty {
            LuaType::Union(union) => union
                .iter()
                .flat_map(|branch| infer::vm::expand_callable_types_in_model(self, branch))
                .collect(),
            ty => infer::vm::expand_callable_types_in_model(self, &ty),
        }
    }

    fn contextual_table_value(&self, owner: &LuaType, key: &LuaMemberKey) -> Option<LuaType> {
        self.contextual_table_value_by_key_type(owner, &key.to_index_type()?)
    }

    fn contextual_key_domain(&self, key: &LuaType) -> Option<LuaType> {
        // A nullable computed key still identifies the value contract on the
        // non-nil path. Key validity is checked separately from callback context.
        Some(match self.contextual_alias_target(key) {
            // Unknown compatibility cannot establish an index value contract.
            LuaType::Unknown | LuaType::Nil => return None,
            LuaType::Union(union) => {
                if union.iter().any(LuaType::is_unknown) {
                    return None;
                }
                let alternatives = union
                    .iter()
                    .filter(|ty| !ty.is_nil())
                    .cloned()
                    .collect::<Vec<_>>();
                if alternatives.is_empty() {
                    return None;
                }
                LuaType::from_vec(alternatives)
            }
            key => key,
        })
    }

    fn contextual_non_nil_owner(&self, owner: &LuaType) -> Option<LuaType> {
        // The constructor supplies the non-nil value of an optional owner.
        // Multiple non-nil owner alternatives remain ambiguous here.
        Some(match self.contextual_alias_target(owner) {
            LuaType::Union(union) => {
                let mut alternatives = union.iter().filter(|ty| !ty.is_nil());
                let owner = alternatives.next()?.clone();
                if alternatives.next().is_some() {
                    return None;
                }
                owner
            }
            owner => owner,
        })
    }

    fn contextual_table_value_by_key_type(
        &self,
        owner: &LuaType,
        key: &LuaType,
    ) -> Option<LuaType> {
        let key = self.contextual_key_domain(key)?;
        let owner = self.contextual_non_nil_owner(owner)?;
        let params = match &owner {
            LuaType::Array(array) => {
                // Match the shared array index signature's integer domain.
                return self
                    .type_check(&key, &LuaType::Integer)
                    .then(|| array.get_base().clone());
            }
            LuaType::TableGeneric(params) => params.as_ref(),
            LuaType::Generic(generic)
                if generic.get_base_type_id() == LuaTypeDeclId::global("table")
                    && generic.get_params().len() == 2
                    && self
                        .type_def_of(&generic.get_base_type_id())
                        .is_none_or(|def| self.is_std_file(def.file_id)) =>
            {
                generic.get_params()
            }
            _ => return None,
        };
        let [expected_key, value] = params.as_slice() else {
            return None;
        };
        self.type_check(&key, expected_key).then(|| value.clone())
    }

    /// Projects field annotations when a closure has no collected parameter or return contract.
    /// This fallback preserves `setmetatable`'s `__call` / `__index` field signatures.
    pub(crate) fn table_field_signature_override(
        &self,
        file_id: FileId,
        closure_syntax: LuaSyntaxId,
        mut params: Vec<(String, Option<LuaType>)>,
        mut ret: LuaType,
    ) -> Option<(Vec<(String, Option<LuaType>)>, LuaType)> {
        let facts = self.file_facts_of(file_id)?;
        let value_syntax = self
            .contextual_closure_value(file_id, closure_syntax)?
            .get_syntax_id();
        facts
            .members
            .iter()
            .find(|member| member.value_syntax == Some(value_syntax))?;
        let signature = facts.signature_by_closure(closure_syntax)?;
        let generics = self.contextual_signature_generics(file_id, signature);
        let docs = self.contextual_field_docs(file_id, closure_syntax)?;
        let mut has_param = false;
        for (name, syntax, nullable) in docs.params {
            let mut ty = infer::vm::bind_signature_generics(
                &self.project_doc_type(file_id, syntax, &[]),
                &generics,
            );
            if nullable {
                ty = LuaType::from_vec(vec![ty, LuaType::Nil]);
            }
            if let Some(slot) = params.iter_mut().find(|(n, _)| n == name.as_str()) {
                slot.1 = Some(ty);
                has_param = true;
            }
        }
        let has_return = docs.returns.is_some();
        let mut returns = Vec::new();
        for syntax in docs.returns.into_iter().flatten() {
            let ty = infer::vm::bind_signature_generics(
                &self.project_doc_type(file_id, syntax, &[]),
                &generics,
            );
            if !matches!(ty, LuaType::Unknown) {
                returns.push(ty);
            }
        }
        if has_return && !returns.is_empty() {
            ret = if returns.len() == 1 {
                returns.pop()?
            } else {
                LuaType::Variadic(Rc::new(VariadicType::Multi(returns)))
            };
        }
        if has_param || has_return {
            Some((params, ret))
        } else {
            None
        }
    }
    /// Signature structure of a closure in any file (used for cross-file member/global function signature resolution).
    pub fn type_of_signature_in_file(
        &self,
        file_id: FileId,
        closure_syntax: LuaSyntaxId,
    ) -> Option<LuaFunctionType> {
        let facts = self.file_facts_of(file_id)?;
        let signature = facts.signature_by_closure(closure_syntax)?;
        let generic_params = self.contextual_signature_generics(file_id, signature);
        let generic_names: Vec<SmolStr> = generic_params
            .iter()
            .map(|param| SmolStr::new(param.get_name()))
            .collect();
        let nullable_params: Vec<SmolStr> = signature
            .docs
            .as_ref()
            .map(|docs| docs.nullable_params.clone())
            .unwrap_or_default();
        let mut params = Vec::new();
        for (index, name) in signature.param_names.iter().enumerate() {
            let mut ty = self
                .analysis()
                .param_type(file_id, closure_syntax, index)
                .map(|shell| {
                    self.analysis()
                        .type_shell_lua_in(file_id, &shell, &generic_names)
                })
                .filter(|ty| !matches!(ty, LuaType::Unknown))
                .or_else(|| {
                    signature.docs.as_ref().and_then(|docs| {
                        docs.param_types
                            .iter()
                            .find(|(param_name, _)| param_name == name)
                            .map(|(_, syntax)| self.project_doc_type(file_id, *syntax, &[]))
                    })
                })
                .unwrap_or(LuaType::Any);
            // Rich object projection keeps names; restore the function's generic scope.
            ty = infer::vm::bind_signature_generics(&ty, &generic_params);
            ty = type_eval::expand_alias_generic(self, &ty);
            // See `type_of_signature`: do not evaluate conditional types before function generics are substituted.
            if nullable_params.iter().any(|n| n == name) {
                ty = LuaType::make_nullable(ty);
            }
            params.push((name.to_string(), Some(ty)));
        }
        let mut ret =
            self.signature_return_type(file_id, closure_syntax, signature, &generic_names);
        ret = type_eval::expand_alias_generic(self, &ret);
        if matches!(ret, LuaType::Unknown)
            && signature.docs.is_none()
            && file_id == self.view.file_id()
        {
            let inferred = infer::closure_return_lua(self, closure_syntax);
            if !matches!(inferred, LuaType::Unknown | LuaType::Any) {
                ret = inferred;
            }
        }
        if allows_field_signature_fallback(signature)
            && let Some((new_params, new_ret)) = self.table_field_signature_override(
                file_id,
                closure_syntax,
                params.clone(),
                ret.clone(),
            )
        {
            params = new_params;
            ret = new_ret;
        }
        let is_variadic = signature.is_variadic;
        let async_state = signature
            .docs
            .as_ref()
            .map(|docs| {
                if docs.is_async {
                    AsyncState::Async
                } else {
                    AsyncState::None
                }
            })
            .unwrap_or(AsyncState::None);
        Some(LuaFunctionType::new(
            async_state,
            signature.is_method,
            is_variadic,
            params,
            ret,
            Some(generic_params),
        ))
    }
    /// Signature structure of a declaration (cross-file: the `Decl` key carries file_id).
    /// One unified entry: declaration identity -> locate `(file, closure)` -> `type_of_signature_in_file`.
    pub fn type_of_decl_signature(&self, decl: &SemanticId) -> Option<LuaFunctionType> {
        let SemanticId::Decl(decl_key) = decl else {
            return None;
        };
        let facts = self.file_facts_of(decl_key.file_id)?;
        let decl = facts.decl_by_id(decl)?;
        let closure_syntax = decl.value_expr_syntax?;
        self.type_of_signature_in_file(decl_key.file_id, closure_syntax)
    }
    /// Structured function type for a `LuaType::Signature` payload.
    ///
    /// This is only a bridge for consuming the legacy value variant; the main
    /// signature API is `type_of_signature(closure_syntax)`. Lookup is O(1)
    /// through `FileFacts::signature_by_position`.
    pub(crate) fn function_type_by_signature_id(
        &self,
        signature_id: &LuaSignatureId,
    ) -> Option<LuaFunctionType> {
        let file_id = signature_id.get_file_id();
        let facts = self.file_facts_of(file_id)?;
        let signature = facts.signature_by_position(signature_id.get_position())?;
        self.type_of_signature_in_file(file_id, signature.closure_syntax)
    }
}
