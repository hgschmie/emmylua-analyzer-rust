use super::flow::DeferredMemberRead;
use super::prelude::*;
use crate::LuaTypeIdentifier;
use crate::semantic_db::TypeDefList;
use crate::semantic_model::type_eval::substitute_named_refs;
use emmylua_parser::{BinaryOperator, LuaBinaryExpr, LuaForStat, LuaIndexExpr, LuaTableExpr};

const STD_IPAIRS: &str = "ipairs";

// A missing initializer (for example a function parameter) cannot
// establish that a nested literal is still independent. When checking the
// enum itself, it leaves the key, class and indirect checks to the caller.
#[derive(PartialEq, Eq)]
enum DirectAlias {
    MayAlias,
    NoMatch,
    Unresolved,
}

struct EnumIterationPath<'a> {
    literal: crate::InFiled<LuaSyntaxId>,
    // None for an inline require.
    root: Option<&'a SemanticId>,
    // Empty for a direct local.
    keys: &'a [LuaMemberKey],
    // Only assignments in the defining file can initialize the path.
    initializing_writes: &'a [SemanticId],
}

// Only a write to a matching field or a computed key can replace a
// prefix of a fresh table. Group those targets before checking receivers.
#[derive(Default)]
struct WriteTargets<'a> {
    named: HashMap<&'a LuaMemberKey, Vec<(&'a AccessPath, SemanticId)>>,
    computed: Vec<&'a AccessPath>,
}

impl<'a> WriteTargets<'a> {
    fn collect(facts: &'a FileFacts, writes: &[cache::IndexedWrite]) -> Option<Self> {
        let mut targets = Self::default();
        for write in writes {
            let usage = facts.member_use(write.access)?;
            // Even getObj().new = 1 can add a key to the enum. Without a
            // receiver we cannot test an assignment for a direct alias.
            let receiver = usage.receiver.as_ref()?;
            if usage.key_expr.is_some() {
                targets.computed.push(receiver);
            } else {
                let id = SemanticId::member(facts.file_id, usage.key_range);
                targets
                    .named
                    .entry(&usage.key)
                    .or_default()
                    .push((receiver, id));
            }
        }
        Some(targets)
    }
}

impl<'db> SemanticModel<'db> {
    pub(crate) fn type_evaluation_errors(&self) -> Vec<Option<LuaTypeDeclId>> {
        self.cache
            .borrow()
            .evaluation_errors
            .iter()
            .cloned()
            .collect()
    }

    // -- Types --

    /// 按当前文件的命名空间和可见性规则解析类型名称.
    pub fn resolve_type_def(&self, name: &str) -> Option<TypeDef> {
        self.view.resolve_type_def(name)
    }

    /// Resolves a named type in a specified file scope (used for cross-file constraint/default projection).
    pub fn resolve_type_def_in(&self, file_id: FileId, name: &str) -> Option<TypeDef> {
        self.analysis().resolve_type_def(file_id, name)
    }

    /// Type name string -> `LuaType` (semantic facade uniformly handles built-in and named types).
    /// Named types that are aliases expand to the alias target type.
    pub fn type_from_name(&self, name: &str) -> LuaType {
        let ty = self.analysis().resolve_named(self.view.file_id(), name);
        if let LuaType::Ref(id) | LuaType::Def(id) = &ty
            && let Some(def) = self.type_def_of(id)
            && def.kind == TypeDefKind::Alias
            && let Some(target) = self.alias_target(&def)
        {
            return target;
        }
        ty
    }

    /// Type declaration identity of `LuaType::Ref/Def` -> `TypeDef`.
    pub fn type_def_of(&self, id: &LuaTypeDeclId) -> Option<TypeDef> {
        self.type_defs_of(id).iter().next().cloned()
    }

    /// Type declaration identity of `LuaType::Ref/Def` -> `TypeDefList`.
    pub fn type_defs_of(&self, id: &LuaTypeDeclId) -> TypeDefList {
        let (scope, name) = match id.get_id() {
            LuaTypeIdentifier::Global(name) => (TypeScope::Global, name.as_str()),
            LuaTypeIdentifier::Internal(workspace_id, name) => {
                (TypeScope::Internal(*workspace_id), name.as_str())
            }
            LuaTypeIdentifier::File(file_id, name) => (TypeScope::File(*file_id), name.as_str()),
        };
        self.analysis().type_defs_in_scope(scope, name)
    }

    /// Convert the `TypeDef` to a `LuaType::Ref`.
    pub fn type_def_ref(&self, def: &TypeDef) -> LuaType {
        LuaType::Ref(def.type_decl_id())
    }

    /// All definition locations of a named type (used by duplicate-type checks).
    pub fn type_def_locations(&self, name: &str) -> Vec<TypeDef> {
        self.analysis()
            .type_def_locations(self.view.file_id(), name)
    }

    /// Whether the doc syntax node is a bare name type (`Base`, not `Base<T>`).
    pub(crate) fn doc_type_is_bare_name(&self, syntax: LuaSyntaxId) -> bool {
        let Some(tree) = self.syntax_tree() else {
            return false;
        };
        let Some(node) = syntax.to_node_from_root(&tree.get_red_root()) else {
            return false;
        };
        matches!(LuaDocType::cast(node), Some(LuaDocType::Name(_)))
    }
    /// Whether a bare name reference has at least one generic parameter without a default (missing required arg -> any).
    pub(crate) fn type_has_missing_required_generic_args(&self, ty: &LuaType) -> bool {
        let id = match ty {
            LuaType::Ref(id) | LuaType::Def(id) => id,
            _ => return false,
        };
        let Some(def) = self.type_def_of(id) else {
            return false;
        };
        !def.generic_params.is_empty()
            && def
                .generic_params
                .iter()
                .any(|param| param.default.is_none())
    }
    /// Pure alias cycle detection: `A -> B -> A` collapses to `any` (returns only cycle results; normal aliases return None).
    pub(crate) fn alias_cycle_any(&self, ty: &LuaType) -> Option<LuaType> {
        let mut current = ty.clone();
        let mut visited = Vec::new();
        loop {
            let id = match &current {
                LuaType::Ref(id) | LuaType::Def(id) => id.clone(),
                _ => return None,
            };
            let def = self.type_def_of(&id)?;
            if def.kind != TypeDefKind::Alias {
                return None;
            }
            if visited.contains(&id) {
                return Some(LuaType::Any);
            }
            visited.push(id.clone());
            current = self.alias_target(&def)?;
        }
    }
    /// Type of a declaration: `---@type` annotation takes priority; closure -> `DocFunction` signature; otherwise VM infers the initializer
    /// (table identity / constants / setmetatable / require special cases); falls back to semantic shell projection when VM fails.
    pub fn type_of_decl(&self, decl: &SemanticId) -> Option<LuaType> {
        if self.is_cancelled() {
            return None;
        }
        let cache_file = match decl {
            SemanticId::Decl(key) => key.file_id,
            SemanticId::Member(key) => key.file_id,
            _ => self.view.file_id(),
        };
        if cache_file != self.file_id() {
            return self.model_for(cache_file).type_of_decl(decl);
        }
        let key = (cache_file, decl.clone());
        {
            let cache = self.cache.borrow();
            if let Some(entry) = cache.decl_type.get(&key) {
                if matches!(entry, cache::CacheEntry::InProgress) {
                    // Keep dependent answers provisional until the initializer finishes.
                    // The outer query discards only the unfinished entries.
                    if let Some(ty) = self.call_initializer_seed(decl) {
                        cache.mark_incomplete();
                        return Some(ty);
                    }
                    // Inferring local a = panel:find() may revisit a.value = ...
                    // before a is known. Keep the empty seed provisional.
                    if self.needs_initializer_retry(decl) {
                        cache.mark_incomplete();
                    }
                }
                return entry.get_inference_seed(&cache).cloned().flatten();
            }
        }
        let _query = cache::QueryCacheScope::new(&self.cache);
        self.cache
            .borrow_mut()
            .decl_type
            .insert(key.clone(), cache::CacheEntry::InProgress);
        let revision = self.cache.borrow().revision();
        let result = self.type_of_decl_impl(decl);
        let mut cache = self.cache.borrow_mut();
        let entry = cache::CacheEntry::finish(result.clone(), cache.is_complete(revision));
        cache.decl_type.insert(key, entry);
        result
    }

    /// Retry reads that depend on an unfinished index or call lookup.
    /// Iterators supply their own types. Other expressions such as `a or b`
    /// do not forward a single lookup and keep their usual recursion seeds.
    /// The inference cache is borrowed here, so use only uncached queries.
    fn needs_initializer_retry(&self, decl: &SemanticId) -> bool {
        let Some(info) = self.file_facts().and_then(|facts| facts.decl_by_id(decl)) else {
            return false;
        };
        if !matches!(info.kind, DeclKind::Local { is_iter: false, .. }) {
            return false;
        }
        let Some(expr) = info.value_expr_syntax else {
            return false;
        };
        let slot = info.multi_return_index.unwrap_or(0);
        match expr.get_kind() {
            // Direct indexing supplies one value and needs no syntax tree lookup.
            LuaSyntaxKind::IndexExpr => slot == 0,
            LuaSyntaxKind::CallExpr | LuaSyntaxKind::AssertCallExpr | LuaSyntaxKind::ParenExpr => {
                self.is_lookup_initializer(expr, slot)
            }
            _ => false,
        }
    }

    fn is_lookup_initializer(&self, expr: LuaSyntaxId, slot: usize) -> bool {
        match self.forwarded_initializer(expr, slot) {
            Some(LuaExpr::IndexExpr(_)) => true,
            Some(LuaExpr::CallExpr(call)) => match call.get_prefix_expr() {
                // Dot, colon and computed calls all resolve a member.
                Some(LuaExpr::IndexExpr(_)) => true,
                // call_initializer_seed cannot project through parentheses or assert.
                Some(LuaExpr::NameExpr(name)) if expr.get_kind() != LuaSyntaxKind::CallExpr => {
                    self.view.resolve_name(name.get_position()).is_some()
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// Follow the result selected through parentheses and assert calls.
    fn forwarded_initializer(&self, expr: LuaSyntaxId, mut slot: usize) -> Option<LuaExpr> {
        let tree = self.syntax_tree()?;
        let mut value = LuaExpr::cast(expr.to_node_from_root(&tree.get_red_root())?)?;
        loop {
            match value {
                LuaExpr::ParenExpr(_) | LuaExpr::IndexExpr(_) if slot > 0 => return None,
                LuaExpr::ParenExpr(paren) => value = paren.get_expr()?,
                LuaExpr::CallExpr(call) if call.is_assert() => {
                    // Pick the argument at slot, or the last argument if there
                    // are fewer. The remainder selects a result of that argument.
                    // In assert(x, f()), slots 1 and 2 select results 0 and 1 of f().
                    let args = call.get_args_list()?;
                    let (index, arg) = args.get_args().enumerate().take(slot + 1).last()?;
                    slot -= index;
                    value = arg;
                }
                _ => return Some(value),
            }
        }
    }

    /// Available call projection in this model's file; Unknown keeps the empty seed.
    /// Declared Any remains a valid dynamic contract.
    /// `type_of_decl` dispatches cross-file declarations before consulting its cache.
    fn call_initializer_seed(&self, decl: &SemanticId) -> Option<LuaType> {
        let facts = self.file_facts()?;
        let info = facts.decl_by_id(decl)?;
        // Parenthesized and other initializers retain the existing empty-seed policy.
        if !matches!(info.kind, DeclKind::Local { is_iter: false, .. })
            || info.value_expr_syntax?.get_kind() != LuaSyntaxKind::CallExpr
        {
            return None;
        }
        // This shell projection has its own expression-cycle guard and does not
        // enter SemanticModel inference or borrow its request-local cache.
        // Recompute while the initializer is active: storing this seed as Ready
        // would hide a different final type. Completed declarations use the cache.
        self.analysis()
            .decl_type_lua(self.file_id(), decl.clone())
            .filter(|ty| !ty.is_unknown())
    }

    pub(crate) fn type_of_decl_impl(&self, decl: &SemanticId) -> Option<LuaType> {
        if let Some(facts) = self.file_facts()
            && let Some(decl) = facts.decl_by_id(decl)
        {
            // Implicit method `self`: type is the method owner's instance type. Once registered as a Param,
            // `type_of_decl_at` flow queries then apply narrowing like `self == ...` on top of this.
            if decl.name == "self"
                && matches!(decl.kind, DeclKind::Param)
                && let Some(closure_syntax) = self.method_closure_for_self_decl(decl)
                && let Some(ty) = self.method_owner_type(closure_syntax)
            {
                return Some(ty);
            }
            // Loop variables of both `for i = a, b, step` and `for k, v in pairs(x)` have no initializer expression,
            // so their types come from the loop header.
            if matches!(decl.kind, DeclKind::Local { is_iter: true, .. })
                && let Some(ty) = self.infer_for_loop_var(decl)
                && !matches!(ty, LuaType::Unknown)
            {
                return Some(ty);
            }
            // `---@type` annotations (including fun<T> structures) take priority over closure signatures;
            // when shell degrades to bare Table / Unknown, rich projection fills in object/keyof/intersection structures.
            if let Some(doc_syntax) = decl.doc_type_syntax {
                if let Some(ty) = self
                    .analysis()
                    .decl_type_lua(self.view.file_id(), decl.id.clone())
                    && !matches!(ty, LuaType::Unknown)
                {
                    // When required generic arguments are missing (`---@type Base`, and at least one parameter has no default),
                    // TypeScript/LuaLS semantics are `any` plus MissingTypeArgument; constraints/Unknown cannot be used as defaults.
                    if matches!(ty, LuaType::Ref(_) | LuaType::Def(_))
                        && self.doc_type_is_bare_name(doc_syntax)
                        && self.type_has_missing_required_generic_args(&ty)
                    {
                        return Some(LuaType::Any);
                    }
                    // Pure alias cycles collapse to any at the declaration type entry; ordinary structural aliases keep the original nominal Ref form.
                    if let Some(any) = self.alias_cycle_any(&ty) {
                        return Some(any);
                    }
                    let expanded = type_eval::expand_alias_generic(self, &ty);
                    let ty = if matches!(expanded, LuaType::Unknown | LuaType::Any) {
                        return Some(expanded);
                    } else {
                        ty
                    };
                    // Rich projection takes priority: structural annotations like Object / Intersection / keyof must not be
                    // overridden by shell's broad Table / Nil fallback.
                    let rich = self.project_doc_type(self.file_id(), doc_syntax, &[]);
                    if !matches!(rich, LuaType::Unknown) && rich != ty {
                        let rich_is_index_not_precise = matches!(
                            &rich,
                            LuaType::Call(call)
                                if call.get_call_kind() == LuaAliasCallKind::Index
                        );
                        if !rich_is_index_not_precise
                            || matches!(ty, LuaType::Table | LuaType::Unknown)
                        {
                            return Some(rich);
                        }
                    }
                    if matches!(ty, LuaType::Table) {
                        if !matches!(rich, LuaType::Unknown) {
                            return Some(rich);
                        }
                    }
                    // When literal unions / constant annotations are downgraded to broad primitives by shell, use rich projection to preserve them.
                    if matches!(
                        ty,
                        LuaType::String | LuaType::Number | LuaType::Integer | LuaType::Boolean
                    ) {
                        let rich = self.project_doc_type(self.file_id(), doc_syntax, &[]);
                        if matches!(
                            rich,
                            LuaType::Union(_)
                                | LuaType::StringConst(_)
                                | LuaType::DocStringConst(_)
                                | LuaType::IntegerConst(_)
                                | LuaType::DocIntegerConst(_)
                                | LuaType::BooleanConst(_)
                                | LuaType::DocBooleanConst(_)
                        ) {
                            return Some(rich);
                        }
                    }
                    return Some(ty);
                }
                let rich = self.project_doc_type(self.file_id(), doc_syntax, &[]);
                if !matches!(rich, LuaType::Unknown) {
                    return Some(rich);
                }
            }
            if matches!(decl.kind, DeclKind::Param)
                && let Some((signature, index)) = facts.signature_and_param_index_of_decl(decl)
                && signature
                    .docs
                    .as_ref()
                    .is_some_and(|docs| docs.param_types.iter().any(|(name, _)| name == &decl.name))
                && let Some(ty) =
                    self.expected_member_param_for_closure(signature.closure_syntax, index)
            {
                return Some(ty);
            }
            // `---@module "name"`: project the declaration directly as a module reference.
            if let Some(module_path) = &decl.module_path
                && let Some(module_file) = self.module_file_of(module_path)
            {
                return Some(LuaType::ModuleRef(module_file));
            }
            // `---@[lsp_optimization("delayed_definition")]`: delay the type until later assignments are resolved.
            if decl.delayed_definition
                && let Some(ty) = self.infer_delayed_definition_type(decl)
            {
                return Some(ty);
            }
            // `---@class Foo` / `---@enum Foo` + `x = {}`: associate the runtime variable following the comment
            // with the type definition even if the variable name differs from the class name. Semantically that runtime table is the class table.
            if let Some(owner_syntax) = decl.owner_syntax
                && let Some(facts) = self.file_facts()
                && let Some(def) = facts
                    .type_def_by_owner_syntax(owner_syntax)
                    .filter(|def| matches!(def.kind, TypeDefKind::Class | TypeDefKind::Enum))
            {
                return Some(self.type_def_ref(def));
            }
            // Parameter declarations: without `---@param`, try inferring closure parameter types from call sites
            // (in `f(function(msg) end)`, msg is determined by `fun(msg: string)`).
            if matches!(decl.kind, DeclKind::Param)
                && let Some(facts) = self.file_facts()
                && let Some((signature, param_index)) =
                    facts.signature_and_param_index_of_decl(decl)
                && !signature
                    .docs
                    .as_ref()
                    .is_some_and(|docs| docs.param_types.iter().any(|(name, _)| name == &decl.name))
            {
                let closure_syntax = signature.closure_syntax;
                let ty = infer::closure_param_lua(self, closure_syntax, param_index);
                if !matches!(ty, LuaType::Unknown) {
                    return Some(self.attach_generic_constraints(ty, closure_syntax));
                }
                // `function a.aaa(x)`: when no call site can be inferred, fill in parameter types from the owner type's field signature.
                if let Some(mut param_ty) =
                    self.expected_member_param_for_closure(closure_syntax, param_index)
                {
                    // `self` in field types must be concretized to the owner instance during function-body variable inference,
                    // but stays SelfInfer in signature types so call checks remain consistent with the original field signature.
                    if let Some(owner_ty) = self.method_owner_type(closure_syntax) {
                        param_ty = infer::vm::replace_self_type(&param_ty, &owner_ty);
                    }
                    return Some(self.attach_generic_constraints(param_ty, closure_syntax));
                }
            }

            // Value is a closure -> function signature structure.
            if let Some(value_syntax) = decl.value_expr_syntax
                && let Some(tree) = self.syntax_tree()
                && let Some(node) = value_syntax.to_node_from_root(&tree.get_red_root())
                && let Some(closure) = LuaClosureExpr::cast(node)
                && let Some(fun) = self.type_of_signature(closure.get_syntax_id())
            {
                return Some(flow::apply_expr_casts(
                    self,
                    value_syntax,
                    LuaType::DocFunction(Rc::new(fun)),
                    flow::ExprCastMode::AsOnly,
                ));
            }
            // Initializer expression: VM inference; re-entrant declaration/expression queries
            // return `None` through `CacheEntry::InProgress`.
            // Index/member-access RHS needs flow-sensitive types to preserve narrowing for table literals/array lengths inside branches.
            if let Some(value_syntax) = decl.value_expr_syntax {
                let use_flow = self
                    .syntax_tree()
                    .and_then(|tree| value_syntax.to_node_from_root(&tree.get_red_root()))
                    .and_then(LuaIndexExpr::cast)
                    .is_some();
                let ty = if use_flow {
                    self.type_of_expr_at(value_syntax, value_syntax.get_range().start())
                } else {
                    flow::type_of_expr_with_cast(self, value_syntax, flow::ExprCastMode::AsOnly)
                };
                if !matches!(ty, LuaType::Unknown) {
                    // Multi-return assignment slot: the `b` in `local a, b = f()` takes f()'s 2nd return.
                    // When a single-return function has no second slot, extra assignment targets stay Any (undeclared missing values),
                    // rather than repeating the whole single return type for later variables.
                    if let Some(return_index) = decl.multi_return_index {
                        if let Some(slot) = ty.get_result_slot_type(return_index) {
                            return Some(slot);
                        }
                        if !ty.contain_multi_return() {
                            return Some(LuaType::Any);
                        }
                    }
                    return Some(ty);
                }
            }
        }
        self.analysis().decl_type_lua(self.file_id(), decl.clone())
    }
    /// 表达式所在词法作用域内的泛型约束, 同名声明由内向外遮蔽.
    pub(crate) fn generic_constraint_at(&self, ty: &LuaType, expr: &LuaExpr) -> Option<LuaType> {
        let (LuaType::Ref(id) | LuaType::Def(id)) = ty else {
            return None;
        };
        if self.type_def_of(id).is_some() {
            return None;
        }
        let facts = self.file_facts()?;
        for closure in expr.ancestors::<LuaClosureExpr>() {
            let Some(docs) = facts
                .signature_by_closure(closure.get_syntax_id())
                .and_then(|signature| signature.docs.as_ref())
            else {
                continue;
            };
            let Some(param) = docs
                .generic_params
                .iter()
                .find(|param| param.name.as_str() == id.get_name())
            else {
                continue;
            };
            let constraint = self.doc_type_lua(param.constraint?);
            return (!matches!(constraint, LuaType::Unknown)).then_some(constraint);
        }
        None
    }

    /// Parameter declarations may lose generic constraints in `type_of_decl`'s fallback path; re-attach them here.
    pub(crate) fn attach_param_decl_constraint(&self, decl: &SemanticId, ty: LuaType) -> LuaType {
        let Some(facts) = self.file_facts() else {
            return ty;
        };
        let Some(decl_info) = facts.decl_by_id(decl) else {
            return ty;
        };
        if !matches!(decl_info.kind, DeclKind::Param) {
            return ty;
        }
        let Some((signature, _)) = facts.signature_and_param_index_of_decl(decl_info) else {
            return ty;
        };
        self.attach_generic_constraints(ty, signature.closure_syntax)
    }
    /// Fills generic constraints from signature docs back into `TplRef` (so constraints survive parameter/return type projection).
    pub(crate) fn attach_generic_constraints(
        &self,
        ty: LuaType,
        closure_syntax: LuaSyntaxId,
    ) -> LuaType {
        let Some(signature) = self
            .file_facts()
            .and_then(|facts| facts.signature_by_closure(closure_syntax))
        else {
            return ty;
        };
        let Some(docs) = &signature.docs else {
            return ty;
        };
        let generic_params = &docs.generic_params;
        match ty {
            LuaType::TplRef(ref tpl) => {
                if let Some(param) = generic_params.iter().find(|g| g.name == tpl.get_name()) {
                    let constraint = param.constraint.map(|syntax| self.doc_type_lua(syntax));
                    let default = tpl.get_default_type().cloned();
                    LuaType::TplRef(Rc::new(GenericTpl::new(
                        tpl.get_tpl_id(),
                        SmolStr::from(tpl.get_name()),
                        constraint,
                        default,
                        tpl.is_const(),
                        None,
                    )))
                } else {
                    ty
                }
            }
            LuaType::Ref(ref id) if generic_params.iter().any(|g| g.name == id.get_name()) => {
                if let Some((index, param)) = generic_params
                    .iter()
                    .enumerate()
                    .find(|(_, g)| g.name == id.get_name())
                {
                    let constraint = param.constraint.map(|syntax| self.doc_type_lua(syntax));
                    LuaType::TplRef(Rc::new(GenericTpl::new(
                        GenericTplId::Type(index as u32),
                        SmolStr::from(id.get_name()),
                        constraint,
                        None,
                        false,
                        None,
                    )))
                } else {
                    ty
                }
            }
            _ => ty,
        }
    }
    /// `---@[lsp_optimization("delayed_definition")]`: no longer treat "uninitialized" as nil,
    /// instead take the union of types from all assignments after that declaration.
    pub(crate) fn infer_delayed_definition_type(&self, decl: &Decl) -> Option<LuaType> {
        let tree = self.syntax_tree()?;
        let chunk = tree.get_chunk_node();
        let mut types = Vec::new();
        for assign in chunk.descendants::<LuaAssignStat>() {
            let (vars, values) = assign.get_var_and_expr_list();
            for (var, value) in vars.into_iter().zip(values) {
                let emmylua_parser::LuaVarExpr::NameExpr(name_expr) = var else {
                    continue;
                };
                if name_expr.get_name_text().as_deref() != Some(decl.name.as_str()) {
                    continue;
                }
                let offset = name_expr.get_position();
                if offset <= decl.name_offset() {
                    continue;
                }
                if self.resolve_name(offset) != Some(decl.id.clone()) {
                    continue;
                }
                let ty = infer::vm::widen_const(&self.type_of_expr(value.get_syntax_id()));
                if !matches!(ty, LuaType::Unknown | LuaType::Any) && !types.contains(&ty) {
                    types.push(ty);
                }
            }
        }
        match types.len() {
            0 => None,
            1 => types.pop(),
            _ => Some(LuaType::from_vec(types)),
        }
    }
    /// Loop variable type of a `for` statement:
    /// numeric loops derive it from the initial value and step (integer only when both are integers),
    /// while `for k, v in pairs(x)` takes it from the iterator's return slots.
    pub(crate) fn infer_for_loop_var(&self, decl: &Decl) -> Option<LuaType> {
        let owner = decl.owner_syntax?;
        let tree = self.syntax_tree()?;
        let node = owner.to_node_from_root(&tree.get_red_root())?;
        if let Some(stat) = LuaForStat::cast(node.clone()) {
            let mut bounds = stat.get_iter_expr();
            let initial = bounds.next()?;
            let initial_ty = self.type_of_expr_at(initial.get_syntax_id(), initial.get_position());
            // The limit does not affect whether the loop stays integral, only the initial value and step do.
            let step_ty = bounds
                .nth(1)
                .map(|step| self.type_of_expr_at(step.get_syntax_id(), step.get_position()))
                .unwrap_or(LuaType::Integer);
            return Some(
                if infer::vm::is_integer_operand(self, &initial_ty, &mut Vec::new())
                    && infer::vm::is_integer_operand(self, &step_ty, &mut Vec::new())
                {
                    LuaType::Integer
                } else {
                    LuaType::Number
                },
            );
        }
        let stat = LuaForRangeStat::cast(node)?;
        let vars = stat.get_var_name_list().collect::<Vec<_>>();
        let index = vars
            .iter()
            .position(|var| var.get_name_text() == decl.name.as_str())?;
        let iter_expr = stat.get_expr_list().next()?;

        if let LuaExpr::CallExpr(call) = &iter_expr {
            let callee = call.get_prefix_expr()?;
            if self.resolves_to_builtin(callee.clone(), "pairs").is_some() {
                let table = call.get_args_list()?.get_args().next()?;
                return self.infer_pairs_slot(&table, index);
            }

            if self.resolves_to_builtin(callee, STD_IPAIRS).is_some() {
                let arg = call.get_args_list()?.get_args().next()?;
                let arg_ty = self.type_of_expr_at(arg.get_syntax_id(), arg.get_position());
                let key = LuaMemberKey::Name(SmolStr::new("__ipairs"));
                if let Some(LuaType::DocFunction(generator)) = self.member_type(&arg_ty, &key)
                    && let Some(slot) = generator.get_ret().get_result_slot_type(index)
                {
                    return Some(slot);
                }
                let callee = self.global_decl(STD_IPAIRS).filter(
                    |decl| matches!(decl, SemanticId::Decl(key) if self.is_std_file(key.file_id)),
                );
                let slot = self.infer_standard_iter_slot(callee, &arg_ty, index)?;
                return Some(if index == 1 {
                    remove_nil_from_type(slot)
                } else {
                    slot
                });
            }
        }

        // Generic iterator functions: `for k in test()` / `for k in iter_fn`.
        // The iteration expression itself evaluates to an iterator function; take its return slots. The first slot (loop key) stops the loop when nil, so remove nil.
        let mut iter_ty = if let LuaExpr::CallExpr(call) = &iter_expr {
            infer::infer_call_with_bindings(self, call.get_syntax_id())
                .map(|(ty, _)| ty)
                .unwrap_or_else(|| self.type_of_expr(iter_expr.get_syntax_id()))
        } else {
            self.type_of_expr(iter_expr.get_syntax_id())
        };
        // Expand function aliases (`---@alias foo fun(...)` -> DocFunction).
        if let LuaType::Ref(id) | LuaType::Def(id) = &iter_ty
            && let Some(def) = self.type_def_of(id)
        {
            if let Some(target) = self.alias_target(&def) {
                iter_ty = target;
            } else if let Some(syntax) = def.call_overloads.first() {
                let overload =
                    self.analysis()
                        .doc_type_lua(def.file_id, *syntax, &def.generic_params);
                if !matches!(overload, LuaType::Unknown) {
                    iter_ty = overload;
                }
            }
        }
        // When a call returns multiple values (`spairs(t)` returns iterator function + table), take the DocFunction as the iterator function.
        if let LuaType::Variadic(variadic) = &iter_ty
            && let VariadicType::Multi(types) = variadic.as_ref()
            && let Some(doc) = types.iter().find_map(|ty| match ty {
                LuaType::DocFunction(fun) => Some(fun.as_ref().clone()),
                _ => None,
            })
        {
            iter_ty = LuaType::DocFunction(Rc::new(doc));
        }
        let LuaType::DocFunction(iter_fun) = iter_ty else {
            return None;
        };
        // If the iterator function comes from a call (`spairs(t)`), infer its internal generics from arguments (`table<K,V>` <- `table<string,integer>`).
        let ret = if let LuaExpr::CallExpr(call) = &iter_expr {
            let mut bindings = infer::unify::TplBindings::new();
            let arg_types: Vec<LuaType> = call
                .get_args_list()
                .map(|list| {
                    list.get_args()
                        .map(|arg| self.type_of_expr(arg.get_syntax_id()))
                        .collect()
                })
                .unwrap_or_default();
            for (param, arg_ty) in iter_fun.get_params().iter().zip(arg_types.iter()) {
                if let Some(param_ty) = &param.1 {
                    let _ = infer::unify::unify_bindings(param_ty, arg_ty, &mut bindings);
                }
            }
            infer::unify::substitute(iter_fun.get_ret(), &bindings)
        } else {
            iter_fun.get_ret().clone()
        };
        let mut slot = ret.get_result_slot_type(index)?;
        // A custom `pairs` signature can leave K/V unbound for an indexed table.
        if slot.contain_tpl()
            && let LuaExpr::CallExpr(call) = &iter_expr
            && let LuaExpr::NameExpr(callee) = call.get_prefix_expr()?
            && callee.get_name_text().as_deref() == Some("pairs")
            && let Some(table) = call.get_args_list()?.get_args().next()
        {
            let table_ty = self.type_of_expr(table.get_syntax_id());
            let callee = self.resolve_name(callee.get_position());
            if let Some(bound) = self.infer_standard_iter_slot(callee, &table_ty, index) {
                slot = bound;
            }
        }
        let slot = type_eval::expand_alias_head(self, &slot)?;
        if index == 0 {
            Some(remove_nil_from_type(slot))
        } else {
            Some(slot)
        }
    }

    const MAX_ENUM_ALIAS_DEPTH: usize = 32;

    // An enum reference can denote the runtime table or a scalar.
    // - Recover direct locals and complete literal paths in a named module.
    // - Keep ordinary inference for global aliases and direct or anonymous exports.
    // - Check the defining and consuming files. Calls and third-file effects
    //   are outside this check, including rawset.
    // - An uncertain write anywhere in either file can suppress recovery.
    //   Examples include M = M or {}, getObj().x = 1, indexed locals such
    //   as cfg = unknown.settings, and aliases of parameters.
    fn resolve_enum_runtime_table(&self, table: &LuaExpr, ty: &LuaType) -> Option<LuaType> {
        let (source, literal) = self.enum_literal(ty)?;
        let recovered =
            LuaType::TableConst(crate::InFiled::new(source.file_id(), literal.get_range()));
        let facts = source.file_facts()?;
        let expr = self.follow_enum_aliases(table.clone())?;
        if let LuaExpr::TableExpr(local) = expr {
            return self
                .local_enum_is_unmodified(&source, &literal, &local)
                .then_some(recovered);
        }
        let (operand, keys) = self.static_field_path(expr)?;
        if keys.is_empty() {
            return None;
        }
        let operand_root = match &operand {
            LuaExpr::NameExpr(name) => Some(self.resolve_name(name.get_position())?),
            _ => None,
        };
        let imported = self.file_id() != source.file_id();
        let binding = if imported {
            // Only a returned name has a Decl. Returning M.defines is an Expr.
            let ModuleExport::Decl { decl, .. } = &facts.module_export else {
                return None;
            };
            if self.require_module_file_of_expr(&operand)? != source.file_id() {
                return None;
            }
            decl
        } else {
            operand_root.as_ref()?
        };
        let (resolved_table_id, initializing_writes) =
            Self::literal_table_path(facts, binding, &keys)?;
        if resolved_table_id != literal.get_syntax_id() {
            return None;
        }
        // Either the defining module or its importer can mutate the same table.
        if imported
            && !self.is_enum_path_unmodified(&EnumIterationPath {
                literal: crate::InFiled::new(source.file_id(), literal.get_syntax_id()),
                root: operand_root.as_ref(),
                keys: &keys,
                initializing_writes: &[],
            })
        {
            return None;
        }
        source
            .is_enum_path_unmodified(&EnumIterationPath {
                literal: crate::InFiled::new(source.file_id(), literal.get_syntax_id()),
                root: Some(binding),
                keys: &keys,
                initializing_writes: &initializing_writes,
            })
            .then_some(recovered)
    }

    fn local_enum_is_unmodified(
        &self,
        source: &Self,
        literal: &LuaTableExpr,
        local: &LuaTableExpr,
    ) -> bool {
        if self.file_id() != source.file_id() || local.get_syntax_id() != literal.get_syntax_id() {
            return false;
        }
        let Some(binding) = source
            .file_facts()
            .and_then(|facts| facts.decl_by_value_syntax(literal.get_syntax_id()))
        else {
            return false;
        };
        self.is_enum_path_unmodified(&EnumIterationPath {
            literal: crate::InFiled::new(source.file_id(), literal.get_syntax_id()),
            root: Some(&binding.id),
            keys: &[],
            initializing_writes: &[],
        })
    }

    fn enum_literal(&self, ty: &LuaType) -> Option<(Self, LuaTableExpr)> {
        let (LuaType::Ref(type_id) | LuaType::Def(type_id)) = ty else {
            return None;
        };
        let defs = self.type_defs_of(type_id);
        let [def] = defs.as_slice() else {
            return None;
        };
        if def.kind != TypeDefKind::Enum {
            return None;
        }
        let source = self.model_for(def.file_id);
        let owner = def
            .owner_syntax?
            .to_node_from_root(&source.syntax_tree()?.get_red_root())?;
        let literal = owner.children().find_map(LuaTableExpr::cast)?;
        Some((source, literal))
    }

    fn static_field_path(&self, mut expr: LuaExpr) -> Option<(LuaExpr, Vec<LuaMemberKey>)> {
        let mut keys = Vec::new();
        loop {
            match expr {
                LuaExpr::ParenExpr(paren) => expr = paren.get_expr()?,
                LuaExpr::IndexExpr(field) => {
                    // FileFacts maps a computed expression key to None.
                    // Only identifiers and literal strings have a name.
                    let key = &self.member_use(field.get_syntax_id())?.key;
                    key.name()?;
                    keys.push(key.clone());
                    expr = field.get_prefix_expr()?;
                }
                _ => break,
            }
        }
        keys.reverse();
        Some((expr, keys))
    }

    // Each prefix must own a literal. In M = { defines = other }, writes
    // to other could otherwise be mistaken for writes to an independent table.
    // Collect only the assignments that initialize the path, such as M.defines = {}.
    fn literal_table_path(
        facts: &FileFacts,
        root: &SemanticId,
        keys: &[LuaMemberKey],
    ) -> Option<(LuaSyntaxId, Vec<SemanticId>)> {
        let decl = facts.decl_by_id(root)?;
        if !matches!(decl.kind, DeclKind::Local { is_iter: false, .. }) {
            return None;
        }
        let mut table = decl.value_expr_syntax?;
        let mut receiver = AccessPath {
            root: root.clone(),
            keys: Vec::new(),
        };
        let mut initializing_writes = Vec::new();
        for key in keys {
            if !LuaTableExpr::can_cast(table.get_kind()) {
                return None;
            }
            let owner = SemanticId::member(facts.file_id, table.get_range());
            // A computed constructor key could replace this field.
            if facts
                .members_of_owner(&owner)
                .any(|field| matches!(field.source, MemberSource::TableField { key_expr: Some(_) }))
            {
                return None;
            }
            let member = Self::unique_field_initializer(facts, &owner, &receiver, key)?;
            if matches!(member.source, MemberSource::Runtime { .. }) {
                // A field assignment must follow the parent literal it initializes.
                if member.id.member_key_range()?.start() < table.get_range().end() {
                    return None;
                }
                initializing_writes.push(member.id.clone());
            }
            table = member.value_syntax?;
            receiver.keys.push(key.clone());
        }
        LuaTableExpr::can_cast(table.get_kind()).then_some((table, initializing_writes))
    }

    // A field can be initialized in its constructor or by a later
    // assignment. If there is more than one candidate, decline recovery.
    fn unique_field_initializer<'a>(
        facts: &'a FileFacts,
        owner: &SemanticId,
        receiver: &AccessPath,
        key: &LuaMemberKey,
    ) -> Option<&'a Member> {
        let fields = facts
            .members_of_owner_named(owner, key.name()?)
            .filter(|member| matches!(member.source, MemberSource::TableField { key_expr: None }));
        let mut candidates = fields.chain(facts.members_of_receiver_key(receiver, key));
        let member = candidates.next()?;
        candidates.next().is_none().then_some(member)
    }

    fn is_enum_path_unmodified(&self, path: &EnumIterationPath<'_>) -> bool {
        let key = cache::EnumWriteKey {
            file: self.file_id(),
            literal: path.literal.clone(),
            root: path.root.cloned(),
            keys: path.keys.to_vec(),
        };
        let revision = {
            let mut cache = self.cache.borrow_mut();
            // A receiver can depend on the loop variable. An in-progress
            // read marks the query incomplete so the outer answer is retried.
            if let Some(entry) = cache.unmodified_enum_paths.get(&key) {
                return entry.get_complete(&cache).copied().unwrap_or(false);
            }
            cache
                .unmodified_enum_paths
                .insert(key.clone(), cache::CacheEntry::InProgress);
            cache.revision()
        };
        let result = self.has_no_enum_writes(path);
        let mut cache = self.cache.borrow_mut();
        if cache.is_complete(revision) && !cache.evaluation_exhausted {
            cache
                .unmodified_enum_paths
                .insert(key, cache::CacheEntry::Ready(result));
        } else {
            cache.unmodified_enum_paths.remove(&key);
        }
        result
    }

    fn is_independent_receiver(
        &self,
        path: &EnumIterationPath<'_>,
        receiver: &AccessPath,
        facts: &FileFacts,
        flow: &FlowTree,
        targets: &WriteTargets<'_>,
    ) -> bool {
        if Some(&receiver.root) == path.root && path.keys.starts_with(&receiver.keys) {
            return false;
        }
        if flow.has_decl_assignment(&receiver.root) {
            return false;
        }
        let Some((_, initializers)) =
            Self::literal_table_path(facts, &receiver.root, &receiver.keys)
        else {
            return false;
        };
        // A fresh t.c may have been replaced through a.c or t[key].
        for (i, key) in receiver.keys.iter().enumerate() {
            let aliases_parent = |target: &AccessPath| {
                self.direct_alias(
                    target,
                    self.file_id(),
                    Some(&receiver.root),
                    &receiver.keys[..i],
                ) != DirectAlias::NoMatch
            };
            if targets.computed.iter().any(|target| aliases_parent(target)) {
                return false;
            }
            if let Some(writes) = targets.named.get(key)
                && writes
                    .iter()
                    .any(|(target, id)| !initializers.contains(id) && aliases_parent(target))
            {
                return false;
            }
        }
        true
    }

    fn has_no_enum_writes(&self, path: &EnumIterationPath<'_>) -> bool {
        let (Some(facts), Some(flow), Some(tree)) =
            (self.file_facts(), self.flow_tree(), self.syntax_tree())
        else {
            return false;
        };
        if path.root.is_some_and(|id| flow.has_decl_assignment(id)) {
            return false;
        }
        let Some(writes) = self.indexed_writes(facts, &tree.get_red_root()) else {
            return false;
        };
        let Some(targets) = WriteTargets::collect(facts, &writes) else {
            return false;
        };
        let mut checked: HashMap<AccessPath, bool> = HashMap::new();
        let mut independent = |receiver: &AccessPath| {
            *checked.entry_ref(receiver).or_insert_with(|| {
                self.is_independent_receiver(path, receiver, facts, flow, &targets)
            })
        };
        // Unlike opts.timeout, opts[key] can overwrite any existing entry
        // or path segment, even when opts is a bare parameter.
        if !targets
            .computed
            .iter()
            .all(|receiver| independent(receiver))
        {
            return false;
        }
        // Only materialize the entry set on a cache miss.
        let Some(source) = self.file_facts_of(path.literal.file_id) else {
            return false;
        };
        let owner = SemanticId::member(path.literal.file_id, path.literal.value.get_range());
        let entries = source
            .members_of_owner(&owner)
            .map(|member| member.key.clone())
            .collect::<HashSet<_>>();
        for member in &facts.members {
            if !matches!(member.source, MemberSource::Runtime { .. })
                || path.initializing_writes.contains(&member.id)
            {
                continue;
            }
            let Some(receiver) = facts.member_receiver(member) else {
                // Assignments without receivers already failed in collect.
                // A function declaration has no assignment node. For these
                // remaining members, check collisions with known names.
                if path.keys.contains(&member.key) || entries.contains(&member.key) {
                    return false;
                }
                continue;
            };
            // M.defines.colors cannot replace M.defines.modes. The
            // common parent is a proven literal. Computed writes were
            // checked separately because they could name either field.
            if Some(&receiver.root) == path.root
                && let Some((next, _)) = path
                    .keys
                    .strip_prefix(receiver.keys.as_slice())
                    .and_then(|rest| rest.split_first())
                && *next != member.key
            {
                continue;
            }
            if !independent(receiver)
                && self.may_write_enum_entry(path, receiver, &member.key, &entries, facts, flow)
            {
                return false;
            }
        }
        true
    }

    // True blocks recovery. Check (1) direct aliases and parent paths,
    // (2) reassignments and overlapping keys, then (3) indirect additions.
    // A class annotation cannot override an alias found in the first step.
    fn may_write_enum_entry(
        &self,
        path: &EnumIterationPath<'_>,
        receiver: &AccessPath,
        key: &LuaMemberKey,
        entries: &HashSet<LuaMemberKey>,
        facts: &FileFacts,
        flow: &FlowTree,
    ) -> bool {
        // 1. An assignment to a parent can replace the whole table.
        if self.direct_alias(receiver, path.literal.file_id, path.root, path.keys)
            == DirectAlias::MayAlias
            || self.may_replace_path_prefix(
                receiver,
                Some(key),
                path.literal.file_id,
                path.root,
                path.keys,
            )
        {
            return true;
        }
        // 2. Check reassignment and keys shared with the enum.
        // This is a file-wide check. Reassignment and fallback operands
        // (opts = opts or {}) can hide aliases even after a fresh initializer.
        if flow.has_decl_assignment(&receiver.root) {
            return true;
        }
        if path.keys.contains(key) || entries.contains(key) {
            return !self.is_proven_separate_class_field(receiver, key);
        }
        // Global receivers are stored by name, not by declaration ID.
        // A file-local assignment such as Alias = colors can add a new key.
        if let SemanticId::Name(name) = &receiver.root
            && facts
                .decls
                .iter()
                .any(|decl| matches!(decl.kind, DeclKind::Global) && decl.name == name.as_str())
        {
            return true;
        }
        self.may_add_entry_via_alias(receiver, key, facts)
    }

    // Step 3 handles new names only. Direct paths and collisions were checked above.
    fn may_add_entry_via_alias(
        &self,
        receiver: &AccessPath,
        key: &LuaMemberKey,
        facts: &FileFacts,
    ) -> bool {
        // With no initializer (e.g. a parameter or loop variable), there
        // is no local alias to follow for a previously unseen key.
        // New entry names can also arrive via t.c.green or a chain of
        // aliases of t.c. Reuse the same alias walk as the loop operand.
        let Some(value) = facts
            .decl_by_id(&receiver.root)
            .and_then(|decl| decl.value_expr_syntax)
        else {
            return false;
        };
        let initializer = self
            .syntax_tree()
            .and_then(|tree| value.to_node_from_root(&tree.get_red_root()))
            .and_then(LuaExpr::cast)
            .and_then(|expr| self.follow_enum_aliases(expr));
        match initializer {
            // Reassignment, parameter aliases, unresolved names or depth limit.
            None => true,
            // settings[id] can be a separate typed record.
            Some(LuaExpr::IndexExpr(_)) => !self.is_proven_separate_class_field(receiver, key),
            // o.c.green = 3 after o = {c = colors} or o = t or {}.
            // The direct fallback case was checked above.
            Some(LuaExpr::TableExpr(_) | LuaExpr::BinaryExpr(_)) => !receiver.keys.is_empty(),
            // A named local initialized by a call can refer to a separate
            // object, as in gui = getGui(). We do not infer which arbitrary
            // calls return the enum. Unlike an unbound getObj().x write, the
            // named receiver has already passed the path and key checks.
            Some(
                LuaExpr::CallExpr(_)
                | LuaExpr::LiteralExpr(_)
                | LuaExpr::ClosureExpr(_)
                | LuaExpr::UnaryExpr(_),
            ) => false,
            // The alias walk normally resolves names and parentheses.
            Some(LuaExpr::NameExpr(_) | LuaExpr::ParenExpr(_) | LuaExpr::TernaryExpr(_)) => true,
        }
    }

    // True exempts an independent class field from the name collision check.
    // An unrelated record can declare an enum entry name as its own field.
    // Only trust the class of a stable local, never an assigned alias.
    fn is_proven_separate_class_field(&self, receiver: &AccessPath, key: &LuaMemberKey) -> bool {
        if !receiver.keys.is_empty()
            || self
                .flow_tree()
                .is_none_or(|flow| flow.has_decl_assignment(&receiver.root))
        {
            return false;
        }
        let Some(decl) = self
            .file_facts()
            .and_then(|facts| facts.decl_by_id(&receiver.root))
        else {
            return false;
        };
        // An annotation on either the lookup or its map may hide an alias.
        let record = match decl.kind {
            DeclKind::Param => self.type_of_decl(&receiver.root),
            DeclKind::Local { is_iter: false, .. } => self.independent_lookup_type(decl),
            _ => None,
        };
        let Some(LuaType::Ref(id) | LuaType::Def(id)) = record.map(remove_nil_from_type) else {
            return false;
        };
        let Some(class) = self.type_def_of(&id) else {
            return false;
        };
        if class.kind != TypeDefKind::Class {
            return false;
        }
        let declares_field = |def: &TypeDef| {
            self.model_for(def.file_id)
                .file_facts()
                .is_some_and(|facts| {
                    facts.members_of_owner(&def.id).any(|field| {
                        field.key == *key && matches!(field.source, MemberSource::DocField)
                    })
                })
        };
        declares_field(&class) || self.base_type_defs(&id).iter().any(declares_field)
    }

    // Only trust a local map after checking its initial entries and writes.
    fn independent_lookup_type(&self, local: &Decl) -> Option<LuaType> {
        let facts = self.file_facts()?;
        let tree_root = self.syntax_tree()?.get_red_root();
        let index = LuaIndexExpr::cast(local.value_expr_syntax?.to_node_from_root(&tree_root)?)?;
        let (LuaExpr::NameExpr(name), keys) = self.static_field_path(index.get_prefix_expr()?)?
        else {
            return None;
        };
        let id = self.resolve_name(name.get_position())?;
        if self.flow_tree()?.has_decl_assignment(&id) {
            return None;
        }
        let decl = facts.decl_by_id(&id)?;
        let annotated = local.doc_type_syntax.is_some();
        if matches!(decl.kind, DeclKind::Param)
            || decl
                .value_expr_syntax
                .is_some_and(|v| v.get_kind() == LuaSyntaxKind::CallExpr)
        {
            // A local annotation can mask a different value. Trust only
            // a class inferred from the parameter or call result itself.
            return if annotated {
                None
            } else {
                self.type_of_decl(&local.id)
            };
        }
        let (map, _) = Self::literal_table_path(facts, &id, &keys)?;
        if !self.map_has_only_fresh_values(facts, &tree_root, map, &id, &keys) {
            return None;
        }
        // For a verified table<K, V>, V is independent of the key.
        // Inferring lookup[v] would re-enter inference of the loop variable.
        if keys.is_empty() && !annotated && decl.doc_type_syntax.is_some() {
            match self.type_of_decl(&id)? {
                LuaType::TableGeneric(args) => return args.get(1).cloned(),
                LuaType::Generic(generic) if generic.get_base_type_id().get_name() == "table" => {
                    return generic.get_params().get(1).cloned();
                }
                _ => {}
            }
        }
        self.type_of_decl(&local.id)
    }

    fn map_has_only_fresh_values(
        &self,
        facts: &FileFacts,
        tree_root: &LuaSyntaxNode,
        map: LuaSyntaxId,
        id: &SemanticId,
        keys: &[LuaMemberKey],
    ) -> bool {
        let owner = SemanticId::member(self.file_id(), map.get_range());
        if !facts.members_of_owner(&owner).all(|field| {
            field
                .value_syntax
                .is_some_and(|item| LuaTableExpr::can_cast(item.get_kind()))
        }) {
            return false;
        }
        let Some(writes) = self.indexed_writes(facts, tree_root) else {
            return false;
        };
        writes.iter().all(|write| {
            let Some(usage) = facts.member_use(write.access) else {
                return false;
            };
            let Some(receiver) = usage.receiver.as_ref() else {
                return false;
            };
            let key = usage.key_expr.is_none().then_some(&usage.key);
            // c2.map = holder replaces container.map when c2 aliases
            // container, even if holder is itself a table constructor.
            if self.may_replace_path_prefix(receiver, key, self.file_id(), Some(id), keys) {
                return false;
            }
            // Only visible aliases of the map itself invalidate its
            // entries. Arbitrary parameter and call effects are not tracked.
            write.assigns_table
                || self.direct_alias(receiver, self.file_id(), Some(id), keys)
                    != DirectAlias::MayAlias
        })
    }

    // Index assignment targets once. The member index alone omits some
    // computed writes, and inspecting all reads per class lookup is costly.
    fn indexed_writes(
        &self,
        facts: &FileFacts,
        tree_root: &LuaSyntaxNode,
    ) -> Option<Rc<Vec<cache::IndexedWrite>>> {
        if let Some(writes) = self.cache.borrow().indexed_writes.get(&self.file_id()) {
            return writes.clone();
        }
        let writes = Self::collect_indexed_writes(facts, tree_root).map(Rc::new);
        self.cache
            .borrow_mut()
            .indexed_writes
            .insert(self.file_id(), writes.clone());
        writes
    }

    fn collect_indexed_writes(
        facts: &FileFacts,
        tree_root: &LuaSyntaxNode,
    ) -> Option<Vec<cache::IndexedWrite>> {
        let mut writes = Vec::new();
        for usage in &facts.member_uses {
            let node = usage.syntax.to_node_from_root(tree_root)?;
            let Some(assign) = node.parent().and_then(LuaAssignStat::cast) else {
                continue;
            };
            let (vars, values) = assign.get_var_and_expr_list();
            let Some(index) = vars
                .iter()
                .position(|var| var.get_syntax_id() == usage.syntax)
            else {
                continue;
            };
            writes.push(cache::IndexedWrite {
                access: usage.syntax,
                assigns_table: matches!(values.get(index), Some(LuaExpr::TableExpr(_))),
            });
        }
        Some(writes)
    }

    // True blocks recovery. A computed key can name any field on the path.
    fn may_replace_path_prefix(
        &self,
        receiver: &AccessPath,
        key: Option<&LuaMemberKey>,
        file: FileId,
        root: Option<&SemanticId>,
        keys: &[LuaMemberKey],
    ) -> bool {
        keys.iter().enumerate().any(|(i, field)| {
            key.is_none_or(|key| key == field)
                && self.direct_alias(receiver, file, root, &keys[..i]) == DirectAlias::MayAlias
        })
    }

    // For sub.modes.pass with sub = constants.defines, the path shrinks as
    // [defines, modes] - [modes] -> [defines] - [defines] -> [] at constants.
    fn direct_alias(
        &self,
        receiver: &AccessPath,
        target_file_id: FileId,
        root: Option<&SemanticId>,
        keys: &[LuaMemberKey],
    ) -> DirectAlias {
        // A different suffix rules out this direct path only. The caller
        // must still check indirect writes such as a table held in a field.
        let Some(mut remaining) = keys.strip_suffix(receiver.keys.as_slice()) else {
            return DirectAlias::NoMatch;
        };
        let mut id = receiver.root.clone();
        // Without syntax, conservatively assume a possible write.
        let (Some(facts), Some(tree), Some(flow)) =
            (self.file_facts(), self.syntax_tree(), self.flow_tree())
        else {
            return DirectAlias::MayAlias;
        };
        let tree_root = tree.get_red_root();
        for _ in 0..Self::MAX_ENUM_ALIAS_DEPTH {
            // The initializer is no longer evidence after any link was reassigned.
            if flow.has_decl_assignment(&id) {
                return DirectAlias::MayAlias;
            }
            // An inline require has no local root. It matches by file below.
            if remaining.is_empty() && Some(&id) == root {
                return DirectAlias::MayAlias;
            }
            // A subtable alias can consume part or all of the remaining path.
            let Some((base, prefix)) = facts
                .decl_by_id(&id)
                .and_then(|decl| decl.value_expr_syntax)
                .and_then(|syntax| syntax.to_node_from_root(&tree_root))
                .and_then(LuaExpr::cast)
                .and_then(|expr| self.static_field_path(expr))
            else {
                return DirectAlias::Unresolved;
            };
            let Some(rest) = remaining.strip_suffix(prefix.as_slice()) else {
                return DirectAlias::NoMatch;
            };
            remaining = rest;
            if let LuaExpr::BinaryExpr(binary) = &base {
                return if self.fallback_may_alias_enum(binary, root, facts) {
                    DirectAlias::MayAlias
                } else {
                    DirectAlias::NoMatch
                };
            }
            let LuaExpr::NameExpr(name) = base else {
                return if remaining.is_empty()
                    && self.require_module_file_of_expr(&base) == Some(target_file_id)
                {
                    DirectAlias::MayAlias
                } else if matches!(base, LuaExpr::CallExpr(_)) {
                    DirectAlias::Unresolved
                } else {
                    DirectAlias::NoMatch
                };
            };
            let Some(next) = self.resolve_name(name.get_position()) else {
                return DirectAlias::Unresolved;
            };
            id = next;
        }
        // Do not assume independence after hitting the alias depth limit.
        DirectAlias::MayAlias
    }

    // Both short-circuit operands must be independent. An unresolved
    // option in opts or {} could itself be the enum.
    fn fallback_may_alias_enum(
        &self,
        binary: &LuaBinaryExpr,
        root: Option<&SemanticId>,
        facts: &FileFacts,
    ) -> bool {
        if !binary
            .get_op_token()
            .is_some_and(|op| matches!(op.get_op(), BinaryOperator::OpOr | BinaryOperator::OpAnd))
        {
            return false;
        }
        let Some((left, right)) = binary.get_exprs() else {
            return true;
        };
        [left, right].iter().any(|operand| match operand {
            LuaExpr::TableExpr(_) => false,
            LuaExpr::NameExpr(name) => {
                let Some(binding) = self.resolve_name(name.get_position()) else {
                    return true;
                };
                Some(&binding) == root
                    || self.flow_tree().is_none_or(|flow| {
                        flow.has_decl_assignment(&binding)
                            || Self::literal_table_path(facts, &binding, &[]).is_none()
                    })
            }
            _ => true,
        })
    }

    // Follow stable local aliases only. A module returning an enum directly or
    // a field storing a reference to another table needs separate identity proof.
    fn follow_enum_aliases(&self, mut expr: LuaExpr) -> Option<LuaExpr> {
        let facts = self.file_facts()?;
        let flow = self.flow_tree()?;
        let root = self.syntax_tree()?.get_red_root();
        for _ in 0..Self::MAX_ENUM_ALIAS_DEPTH {
            expr = match expr {
                LuaExpr::ParenExpr(paren) => paren.get_expr()?,
                LuaExpr::NameExpr(name) => {
                    let id = self.resolve_name(name.get_position())?;
                    let decl = facts.decl_by_id(&id)?;
                    if !matches!(decl.kind, DeclKind::Local { is_iter: false, .. })
                        || flow.has_decl_assignment(&id)
                    {
                        return None;
                    }
                    LuaExpr::cast(decl.value_expr_syntax?.to_node_from_root(&root)?)?
                }
                _ => return Some(expr),
            };
        }
        None
    }

    fn infer_pairs_slot(&self, table: &LuaExpr, index: usize) -> Option<LuaType> {
        // Use the type narrowed by guards at the loop header.
        let table_ty = self.type_of_expr_at(table.get_syntax_id(), table.get_position());
        let table_ty = self
            .resolve_enum_runtime_table(table, &table_ty)
            .unwrap_or(table_ty);
        let literal = match &table_ty {
            LuaType::TableConst(literal) => Some(literal),
            _ => None,
        };
        let metatable = member::metatable_type(self, Some(table), literal);
        if let Some(LuaType::Union(alternatives)) = &metatable {
            let slots = alternatives
                .iter()
                .map(|meta| self.infer_pairs_slot_with_metatable(&table_ty, Some(meta), index))
                .collect::<Option<Vec<_>>>()?;
            return Some(LuaType::from_vec(slots));
        }
        self.infer_pairs_slot_with_metatable(&table_ty, metatable.as_ref(), index)
    }

    fn infer_pairs_slot_with_metatable(
        &self,
        table_ty: &LuaType,
        metatable: Option<&LuaType>,
        index: usize,
    ) -> Option<LuaType> {
        let key = LuaMemberKey::Name(SmolStr::new("__pairs"));
        let receiver = metatable.unwrap_or(table_ty);
        let generator = match metatable {
            // Lua reads the stored field of a literal metatable directly.
            Some(meta @ LuaType::TableConst(_)) => member::direct_member_info(self, meta, &key),
            None if matches!(table_ty, LuaType::TableConst(_)) => None,
            // A dictionary index signature alone does not declare a metamethod.
            _ => self.declared_pairs_generator(receiver, &key),
        }
        .filter(|info| !info.typ.is_nil());
        if let Some(generator) = &generator {
            let slot = self.infer_pairs_metamethod_slot(receiver, generator, index);
            if slot.is_some() || metatable.is_none() {
                return slot;
            }
        }

        let callee = self
            .global_decl("pairs")
            .filter(|decl| matches!(decl, SemanticId::Decl(key) if self.is_std_file(key.file_id)));
        // Apply the shortcut only to the standard pairs declaration.
        let record_slot = if callee.is_some() {
            self.named_record_slot(table_ty, index)
        } else {
            None
        };
        let slot =
            record_slot.or_else(|| self.infer_standard_iter_slot(callee, table_ty, index))?;
        // A typed metatable may store a generator at a dynamic key. Both the
        // custom iterator and the default iterator are possible in that case.
        if let Some(meta) = metatable
            && !matches!(meta, LuaType::TableConst(_))
            && generator.is_none()
            && let Some(possible) = self.member_info(meta, &key)
            && let Some(custom) = self.infer_pairs_metamethod_slot(meta, &possible, index)
        {
            return Some(LuaType::from_vec(vec![slot, custom]));
        }
        // The default iterator visits stored entries. Assigning nil removes an entry.
        let default_iterator = generator.is_none()
            && matches!(
                metatable,
                None | Some(LuaType::Nil | LuaType::TableConst(_) | LuaType::Object(_))
            );
        Some(if index == 1 && default_iterator {
            remove_nil_from_type(slot)
        } else {
            slot
        })
    }

    fn declared_pairs_generator(
        &self,
        receiver: &LuaType,
        key: &LuaMemberKey,
    ) -> Option<member::MemberInfo> {
        let declared = member::member_infos_with_key(self, receiver, key)
            .into_iter()
            .next()?;
        if matches!(receiver, LuaType::Intersection(_)) {
            // Check for incompatible declarations across intersection members.
            return self.member_info(receiver, key);
        }
        Some(declared)
    }

    /// Infer a pairs key or value from the declared fields of a named record.
    /// - Values approximate the declared fields. An open class can contain
    ///   undeclared values outside this union. The caller removes nil only
    ///   for the default iterator, after considering custom generators.
    /// - Skip classes bound to runtime tables, even for instance parameters.
    /// - Leave indexed collections and numeric-only classes to the standard iterator.
    fn named_record_slot(&self, table: &LuaType, index: usize) -> Option<LuaType> {
        // pairs yields a key (slot 0) and a value (slot 1).
        if index > 1 {
            return None;
        }
        let expanded = type_eval::expand_alias_head(self, table)?;
        let table = &expanded;
        // Def is the class table. Ref can describe either the table or an
        // instance, so we also check the class binding below.
        let id = match table {
            LuaType::Ref(id) => id,
            LuaType::Generic(generic) => generic.get_base_type_id_ref(),
            _ => return None,
        };
        // Require one definition for the iterated class. Ancestors contribute
        // fields through class_fields, not their table identity or exactness.
        let defs = self.type_defs_of(id);
        let [def] = defs.as_slice() else {
            return None;
        };
        if def.kind != TypeDefKind::Class || may_be_bound_to_runtime_table(def) {
            return None;
        }
        // While fields are being resolved, use the standard iterator.
        // QueryCacheScope discards that provisional result.
        let record = self
            .require_complete(|| member::class_fields(self, table))
            .ok()?;
        // Keep the standard iterator for indexed and purely numeric types.
        if !record.get_index_access().is_empty()
            || !record.get_fields().keys().any(LuaMemberKey::is_name)
            || !self.has_only_named_bases(id)
        {
            return None;
        }
        // Give the union a stable order independent of hash iteration.
        let mut fields: Vec<_> = record.get_fields().iter().collect();
        fields.sort_unstable_by_key(|(key, _)| *key);
        let mut slots = Vec::with_capacity(fields.len());
        for (key, ty) in fields {
            // Check keys even for values so both slots fall back together.
            // Exact children keep literal keys, including inherited ones.
            // Open records widen keys because extra fields may exist.
            let key_ty = match key {
                LuaMemberKey::Name(_) if !def.flags.exact => LuaType::String,
                LuaMemberKey::Integer(_) if !def.flags.exact => LuaType::Integer,
                _ => key.to_index_type()?,
            };
            slots.push(if index == 0 { key_ty } else { ty.clone() });
        }
        Some(LuaType::union(slots))
    }

    // Tuple parents contribute positional elements that class_fields
    // cannot see. A plain table base supplies no extra slots.
    fn has_only_named_bases(&self, id: &LuaTypeDeclId) -> bool {
        let mut pending = self.base_types(id);
        let mut seen = HashSet::new();
        while let Some(base) = pending.pop() {
            let base_id = match type_eval::expand_alias_head(self, &base) {
                Some(LuaType::Ref(id) | LuaType::Def(id)) => id,
                Some(LuaType::Generic(generic)) => generic.get_base_type_id(),
                Some(LuaType::Table) => continue,
                _ => return false,
            };
            if seen.insert(base_id.clone()) {
                pending.extend(self.base_types(&base_id));
            }
        }
        true
    }

    fn infer_pairs_metamethod_slot(
        &self,
        receiver: &LuaType,
        generator: &member::MemberInfo,
        index: usize,
    ) -> Option<LuaType> {
        let generator_ty = type_eval::expand_alias_head(self, &generator.typ)?;
        let ret = match &generator_ty {
            LuaType::DocFunction(fun) => fun.get_ret().clone(),
            LuaType::Function => {
                let file = generator.file_id?;
                let member = self
                    .file_facts_of(file)?
                    .member_by_id(generator.id.as_ref()?)?;
                let ret = self
                    .type_of_signature_in_file(file, member.value_syntax?)?
                    .get_ret()
                    .clone();
                type_eval::class_generic_map(self, receiver)
                    .map(|bindings| substitute_named_refs(&ret, &bindings))
                    .unwrap_or(ret)
            }
            _ => return None,
        };
        // The first result is the iterator. Its second result can be nil.
        let iterator = type_eval::expand_alias_head(self, &ret.get_result_slot_type(0)?)?;
        let LuaType::DocFunction(iterator) = iterator else {
            return None;
        };
        let slot = iterator.get_ret().get_result_slot_type(index)?;
        Some(if index == 0 {
            remove_nil_from_type(slot)
        } else {
            slot
        })
    }

    /// Take a slot from the iterator returned by the standard function signature.
    fn infer_standard_iter_slot(
        &self,
        callee: Option<SemanticId>,
        arg_ty: &LuaType,
        index: usize,
    ) -> Option<LuaType> {
        // Integer-index members of named types (`@field [integer] string` / `@field [1] string`)
        // do not need global pairs/ipairs signatures; infer directly from the type definition.
        if let LuaType::Ref(id) | LuaType::Def(id) = &arg_ty {
            if let Some(ty) = self.infer_iter_from_type_def(id, index) {
                return Some(ty);
            }
        }
        let callee_decl = callee?;
        let decl_file = match &callee_decl {
            SemanticId::Decl(key) => key.file_id,
            _ => self.view.file_id(),
        };
        let facts = self.file_facts_of(decl_file)?;
        let facts_decl = facts.decl_by_id(&callee_decl)?;
        let closure_syntax = facts_decl.value_expr_syntax?;
        let signature = facts.signature_by_closure(closure_syntax)?;
        let docs = signature.docs.as_ref()?;
        let generic_params = &docs.generic_params;
        let (key_id, value_id) = match generic_params.len() {
            // ipairs has a fixed integer key and declares only its value generic.
            1 if facts_decl.name.as_str() == STD_IPAIRS && self.is_std_file(decl_file) => {
                (None, GenericTplId::Type(0))
            }
            // The general iterator signature declares its key before its value.
            n if n >= 2 => (Some(GenericTplId::Type(0)), GenericTplId::Type(1)),
            _ => return None,
        };
        // alias expansion (`MatchersObject` -> object).
        let mut iter_arg = arg_ty.clone();
        let mut visited = Vec::new();
        #[allow(clippy::while_let_loop)]
        loop {
            let (LuaType::Ref(id) | LuaType::Def(id)) = &iter_arg else {
                break;
            };
            if visited.contains(id) {
                break;
            }
            visited.push(id.clone());
            let Some(def) = self.type_def_of(id) else {
                break;
            };
            let mut target = self.alias_target(&def);
            if target
                .as_ref()
                .is_none_or(|ty| matches!(ty, LuaType::Table))
                && let Some(syntax) = def.alias_type
            {
                let rich = self.project_doc_type(def.file_id, syntax, &[]);
                if !matches!(rich, LuaType::Unknown) {
                    target = Some(rich);
                }
            }
            let Some(target) = target else {
                break;
            };
            iter_arg = target;
        }
        let (key_ty, value_ty) = self.collection_key_value_types(&iter_arg)?;
        let mut bindings = infer::unify::TplBindings::new();
        if let Some(key_id) = key_id {
            bindings.insert(key_id, key_ty);
        }
        bindings.insert(value_id, value_ty);
        // Resolves the inner return slots of `---@return fun(tbl:any):K, V`.
        let return_syntax = docs.returns.first()?;
        let tree = self.syntax_tree_of(decl_file)?;
        let node = return_syntax.to_node_from_root(&tree.get_red_root())?;
        let Some(LuaDocType::Func(func_doc)) = LuaDocType::cast(node) else {
            return None;
        };
        let return_list = func_doc.get_return_type_list()?;
        let mut slots = Vec::new();
        for ret in return_list.get_return_type_list() {
            if let (_, Some(ret_type)) = ret.get_name_and_type() {
                slots.push(self.analysis().doc_type_lua(
                    decl_file,
                    ret_type.get_syntax_id(),
                    &docs.generic_params,
                ));
            }
        }
        let slot = slots.get(index)?;
        let substituted = infer::unify::substitute(slot, &bindings);
        (!matches!(substituted, LuaType::Unknown)).then_some(substituted)
    }
    /// Structural key/value types shared by iterator inference and generic collection calls.
    /// Every union alternative must provide a collection shape; unknown or invalid
    /// alternatives must not silently leave only the known branch's element type.
    pub(crate) fn collection_key_value_types(
        &self,
        arg_ty: &LuaType,
    ) -> Option<(LuaType, LuaType)> {
        self.collection_key_value_types_inner(arg_ty, &[])
    }

    fn collection_key_value_types_inner(
        &self,
        arg_ty: &LuaType,
        path: &[LuaType],
    ) -> Option<(LuaType, LuaType)> {
        if path.contains(arg_ty) || path.len() >= 32 {
            return None;
        }
        let mut path = path.to_vec();
        path.push(arg_ty.clone());
        let named = match arg_ty {
            LuaType::Ref(id) | LuaType::Def(id) => Some((id, None)),
            LuaType::Generic(generic) if generic.get_base_type_id().get_name() != "table" => {
                Some((
                    generic.get_base_type_id_ref(),
                    Some(generic.get_params().as_slice()),
                ))
            }
            _ => None,
        };
        if let Some((id, params)) = named {
            let instantiate = |ty: LuaType| match params {
                Some(params) => self.substitute_generic_params(&ty, params),
                None => ty,
            };
            if let Some(def) = self.type_def_of(id)
                && def.kind == TypeDefKind::Alias
            {
                return self.collection_key_value_types_inner(
                    &instantiate(self.alias_target(&def)?),
                    &path,
                );
            }
            for base in self.base_types(id) {
                if let Some(types) =
                    self.collection_key_value_types_inner(&instantiate(base), &path)
                {
                    return Some(types);
                }
            }
        }
        Some(match arg_ty {
            LuaType::Union(union) => {
                let (keys, values): (Vec<_>, Vec<_>) = union
                    .iter()
                    .map(|component| self.collection_key_value_types_inner(component, &path))
                    .collect::<Option<Vec<_>>>()?
                    .into_iter()
                    .unzip();
                (LuaType::from_vec(keys), LuaType::from_vec(values))
            }
            LuaType::Any => (LuaType::Any, LuaType::Any),
            LuaType::TableConst(table) => {
                let owner = SemanticId::member(table.file_id, table.value);
                let mut keys: Vec<LuaType> = Vec::new();
                let mut values: Vec<LuaType> = Vec::new();
                for member_ref in self.members_of_owner(&owner).iter() {
                    let Some(facts) = self.file_facts_of(member_ref.file_id) else {
                        continue;
                    };
                    let Some(member) = facts.member_by_id(&member_ref.id) else {
                        continue;
                    };
                    // Syntax IDs are local to the file that defines this member.
                    let member_model = self.model_for(member_ref.file_id);
                    // Prefer the real type of a computed key from the syntax tree (`[severity.ERROR]` / `[key]`).
                    // Only try for Name keys: implicit integer keys' key_range hits the value expression and cannot be used as a key.
                    let computed_key = if matches!(member.key, LuaMemberKey::Name(_)) {
                        member.id.member_key_range().and_then(|key_range| {
                            let tree = self.syntax_tree_of(member_ref.file_id)?;
                            let chunk = tree.get_chunk_node();
                            chunk
                                .descendants::<LuaExpr>()
                                .find(|expr| expr.get_range() == key_range)
                                .map(|expr| member_model.type_of_expr(expr.get_syntax_id()))
                                .filter(|ty| !matches!(ty, LuaType::Unknown))
                        })
                    } else {
                        None
                    };
                    let key = match computed_key {
                        Some(ty) => ty,
                        None => match &member.key {
                            LuaMemberKey::Integer(i) => LuaType::IntegerConst(*i),
                            LuaMemberKey::Name(name) => {
                                LuaType::StringConst(SmolStr::new(name.as_str()).into())
                            }
                            _ => continue,
                        },
                    };
                    let value = if let Some(value_syntax) = member.value_syntax {
                        member_model.type_of_expr(value_syntax)
                    } else {
                        member_model
                            .type_of_member(&member_ref.id)
                            .unwrap_or(LuaType::Unknown)
                    };
                    // Table-literal member values are displayed as doc constants (old chain semantics).
                    let value = match value {
                        LuaType::IntegerConst(i) => LuaType::DocIntegerConst(i),
                        LuaType::StringConst(s) => LuaType::DocStringConst(s.clone()),
                        other => other,
                    };
                    if !keys.contains(&key) {
                        keys.push(key);
                    }
                    if !values.contains(&value) {
                        values.push(value);
                    }
                }
                let key_ty = if keys.is_empty() {
                    LuaType::Unknown
                } else if keys.len() == 1 {
                    keys.pop()?
                } else {
                    LuaType::union(keys)
                };
                let value_ty = if values.is_empty() {
                    LuaType::Unknown
                } else if values.len() == 1 {
                    values.pop()?
                } else {
                    LuaType::union(values)
                };
                (key_ty, value_ty)
            }
            LuaType::Ref(id) | LuaType::Def(id) => {
                (LuaType::Integer, self.infer_iter_from_type_def(id, 1)?)
            }
            LuaType::Object(object) => {
                let value = object
                    .get_fields()
                    .values()
                    .next()
                    .cloned()
                    .or_else(|| object.get_index_access().first().map(|(_, ty)| ty.clone()))
                    .unwrap_or(LuaType::Unknown);
                (LuaType::String, value)
            }
            LuaType::Array(array) => (LuaType::Integer, array.get_base().clone()),
            LuaType::TableGeneric(params) if params.len() == 2 => {
                (params[0].clone(), params[1].clone())
            }
            LuaType::Generic(generic) if generic.get_base_type_id().get_name() == "table" => {
                let params = generic.get_params();
                (
                    params.first().cloned().unwrap_or(LuaType::Unknown),
                    params.get(1).cloned().unwrap_or(LuaType::Unknown),
                )
            }
            _ => return None,
        })
    }
    /// Infers `ipairs` slots from integer-index members, including inherited generic members.
    pub(crate) fn infer_iter_from_type_def(
        &self,
        id: &LuaTypeDeclId,
        index: usize,
    ) -> Option<LuaType> {
        let typ = LuaType::Ref(id.clone());
        let mut context = type_check::TypeCheckContext::new(self, false);
        let mut values = Vec::new();
        for info in self.member_infos(&typ) {
            if info.key.is_integer() && !values.contains(&info.typ) {
                values.push(info.typ);
            }
        }
        for info in self.index_infos(&typ) {
            match type_check::integer_index_applies(&mut context, &info.key_type) {
                Ok(true) => {
                    if !values.contains(&info.value_type) {
                        values.push(info.value_type);
                    }
                }
                Ok(false) => {}
                Err(_) => {
                    self.cache.borrow().mark_incomplete();
                    return None;
                }
            }
        }
        if values.is_empty() {
            return None;
        }
        let value_ty = if values.len() == 1 {
            values.pop()?
        } else {
            LuaType::union(values)
        };
        Some(if index == 0 {
            LuaType::Integer
        } else {
            value_ty
        })
    }
    /// A member's declared type (keyed by declaring file, supports cross-file members; `@field` members carry the owner's generic context).
    pub fn type_of_member(&self, member: &SemanticId) -> Option<LuaType> {
        let cache_file = match member {
            SemanticId::Member(key) => key.file_id,
            _ => self.view.file_id(),
        };
        if cache_file != self.file_id() {
            return self.model_for(cache_file).type_of_member(member);
        }
        let key = (cache_file, member.clone());
        {
            let cache = self.cache.borrow();
            if let Some(entry) = cache.member_type.get(&key) {
                return entry.get_inference_seed(&cache).cloned().flatten();
            }
        }
        let _query = cache::QueryCacheScope::new(&self.cache);
        self.cache
            .borrow_mut()
            .member_type
            .insert(key.clone(), cache::CacheEntry::InProgress);
        let revision = self.cache.borrow().revision();
        let result = self.type_of_member_impl(member);
        let mut cache = self.cache.borrow_mut();
        let entry = cache::CacheEntry::finish(result.clone(), cache.is_complete(revision));
        cache.member_type.insert(key, entry);
        result
    }
    pub(crate) fn type_of_member_impl(&self, member: &SemanticId) -> Option<LuaType> {
        let member_file = self.file_id();
        // Literal integers in `---@enum` table fields stay constant (`severity.ERROR` -> IntegerConst(1)).
        if let Some(enum_const) = self.enum_member_const(member_file, member) {
            return Some(enum_const);
        }
        // An explicit member annotation takes precedence over its initializer.
        // Rich projection retains anonymous object/index-signature contracts.
        if let Some(facts) = self.file_facts_of(member_file)
            && let Some(member_def) = facts.member_by_id(member)
            && !matches!(member_def.owner, SemanticId::TypeDef(_))
            && let Some(syntax) = member_def.doc_type_syntax
        {
            let scopes = crate::semantic_db::query::member_annotation_generic_scopes(
                self.db(),
                member_file,
                member_def,
            );
            // Allocate the complete class group before filtering shadowed names,
            // so remaining class argument indices and constraints stay intact.
            let generics: Vec<_> = self
                .generic_tpls_with_metadata(member_file, &scopes.owner)
                .into_iter()
                .filter(|generic| !scopes.lexical_names.contains(generic.get_name()))
                .collect();
            let ty = self.project_doc_type(member_file, syntax, &[]);
            return Some(infer::vm::bind_signature_generics(&ty, &generics));
        }
        if let Some(facts) = self.file_facts_of(member_file)
            && let Some(def) = facts.member_by_id(member)
        {
            let doc_syntax = match def.source {
                MemberSource::DocField => def.value_syntax,
                _ => def.doc_type_syntax,
            };
            if let Some(syntax) = doc_syntax {
                let generics = facts
                    .type_def_by_id(&def.owner)
                    .map(|owner| owner.generic_params.as_slice())
                    .unwrap_or(&[]);
                let mut ty = self.project_doc_type(member_file, syntax, generics);
                if def.is_nullable && !ty.is_nullable() {
                    ty = LuaType::from_vec(vec![ty, LuaType::Nil]);
                }
                return Some(ty);
            }
        }
        // A class annotated directly on a table field identifies that value,
        // rather than inheriting the containing table's class identity.
        if let Some(facts) = self.file_facts_of(member_file)
            && let Some(field) = facts.member_by_id(member)
            && field.doc_type_syntax.is_none()
            && let Some(value) = field.value_syntax
            && let Some(tree) = self.syntax_tree_of(member_file)
            && let Some(table) = value
                .to_node_from_root(&tree.get_red_root())
                .and_then(LuaTableExpr::cast)
            && let Some(field) = table.get_parent::<LuaTableField>()
            && let Some(def) = facts.type_def_by_owner_syntax(field.get_syntax_id())
            && matches!(def.kind, TypeDefKind::Class | TypeDefKind::Enum)
        {
            return Some(self.type_def_ref(def));
        }
        // Runtime member assignments prefer VM projection: the TypeShell path does not perform higher-order generic call inference,
        // and would keep `E.foo_wrapped = wrap(function(a) ... end)` as `fun(...: T...)`.
        // Cycles/reentry are handled by `CacheEntry::InProgress` in the shared cache.
        if let Some(facts) = self.file_facts_of(member_file)
            && let Some(member_def) = facts.member_by_id(member)
            && !matches!(member_def.owner, SemanticId::TypeDef(_))
            && let Some(value_syntax) = member_def.value_syntax
        {
            // Table-literal fields keep the expression type from construction (`[key] = 1`, named fields
            // `foo = 123` keep `IntegerConst`; flow/type matching widens when `number` is needed).
            // Reentry is handled by `CacheEntry::InProgress` in the shared cache.
            let vm_ty = (|| {
                let tree = self.syntax_tree_of(member_file)?;
                let node = value_syntax.to_node_from_root(&tree.get_red_root())?;
                let expr = LuaExpr::cast(node)?;
                let mut inner_expr = expr.clone();
                while let LuaExpr::ParenExpr(paren) = inner_expr {
                    inner_expr = paren.get_expr()?;
                }
                let eval = if self.is_initializer_table_field(&member_def) {
                    flow::type_of_expr_with_cast(
                        self,
                        expr.get_syntax_id(),
                        flow::ExprCastMode::AsOnly,
                    )
                } else if matches!(expr, LuaExpr::CallExpr(_))
                    || (member_def.doc_type_syntax.is_none()
                        && matches!(&inner_expr, LuaExpr::UnaryExpr(unary)
                            if unary.get_op_token().is_some_and(|op|
                                op.get_op() == emmylua_parser::UnaryOperator::OpLen)))
                {
                    // Keep upstream inline assertions while projecting unannotated
                    // length assignments through the VM's builtin/operator result.
                    flow::type_of_expr_with_cast(self, value_syntax, flow::ExprCastMode::AsOnly)
                } else {
                    return None;
                };
                (!matches!(eval, LuaType::Unknown)).then_some(eval)
            })();
            if let Some(ty) = vm_ty {
                return Some(ty);
            }
        }

        let shell = self.analysis().member_type(member_file, member.clone())?;
        let generic_names = self.member_generic_names(member_file, member);
        let ty = self
            .analysis()
            .type_shell_lua_in(member_file, &shell, &generic_names);
        let ty = if let Some(facts) = self.file_facts_of(member_file)
            && let Some(member_def) = facts.member_by_id(member)
            && member_def.doc_type_syntax.is_none()
            && let Some(value_syntax) = member_def.value_syntax
        {
            flow::apply_expr_casts(self, value_syntax, ty, flow::ExprCastMode::AsOnly)
        } else {
            ty
        };
        Some(ty)
    }
    /// 表构造字段的来源由 facts 记录, 无需查找表节点或声明初始化表达式.
    pub(crate) fn is_initializer_table_field(&self, member_def: &Member) -> bool {
        member_def.value_syntax.is_some()
            && matches!(member_def.source, MemberSource::TableField { .. })
    }
    /// 枚举声明绑定的运行时表.
    pub(crate) fn enum_table_owner(&self, def: &TypeDef) -> Option<SemanticId> {
        let tree = self.syntax_tree_of(def.file_id)?;
        let owner = def.owner_syntax?.to_node_from_root(&tree.get_red_root())?;
        let table = owner.children().find_map(LuaTableExpr::cast)?;
        Some(SemanticId::member(def.file_id, table.get_range()))
    }

    /// If the member belongs to an `---@enum` table and its value is an integer literal, return the corresponding IntegerConst.
    pub(crate) fn enum_member_const(
        &self,
        member_file: FileId,
        member: &SemanticId,
    ) -> Option<LuaType> {
        let facts = self.file_facts_of(member_file)?;
        let member_def = facts.member_by_id(member)?;
        if !matches!(member_def.owner, SemanticId::Member(_)) {
            return None;
        }
        let tree = self.syntax_tree_of(member_file)?;
        crate::semantic_db::query::member_owner_type_def(facts, tree, member_def)
            .filter(|def| matches!(def.kind, TypeDefKind::Enum))?;
        let value_syntax = member_def.value_syntax?;
        let node = value_syntax.to_node_from_root(&tree.get_red_root())?;
        let literal = LuaLiteralExpr::cast(node)?;
        match literal.get_literal()? {
            LuaLiteralToken::Number(number) => match number.get_number_value() {
                NumberResult::Int(i) => Some(LuaType::IntegerConst(i)),
                NumberResult::Uint(u) => Some(LuaType::IntegerConst(u as i64)),
                _ => None,
            },
            _ => None,
        }
    }
    /// Generic parameter names of the owner type for `@field` members; runtime members (owner = Decl) are associated
    /// with the type definition via the statement owned by the `---@class X<T>` comment to get X's generic parameter names.
    pub(crate) fn member_generic_names(
        &self,
        member_file: FileId,
        member: &SemanticId,
    ) -> Vec<SmolStr> {
        let Some(facts) = self.file_facts_of(member_file) else {
            return Vec::new();
        };
        let Some(member) = facts.member_by_id(member) else {
            return Vec::new();
        };
        let type_def_id = match &member.owner {
            SemanticId::TypeDef(type_def_id) => Some(SemanticId::TypeDef(type_def_id.clone())),
            SemanticId::Decl(_) => facts
                .decl_by_id(&member.owner)
                .and_then(|owner_decl| {
                    owner_decl
                        .owner_syntax
                        .and_then(|syntax| facts.type_def_by_owner_syntax(syntax))
                })
                .map(|def| def.id.clone()),
            _ => None,
        };
        let Some(type_def_id) = type_def_id else {
            return Vec::new();
        };
        let Some(def) = facts.type_def_by_id(&type_def_id) else {
            return Vec::new();
        };
        def.generic_params.iter().map(|g| g.name.clone()).collect()
    }
    /// All members of a prefix type (completion candidates; `@field` + inheritance + runtime values, with generic substitution).
    pub fn member_infos(&self, prefix_type: &LuaType) -> Vec<member::MemberInfo> {
        let key = (self.file_id(), prefix_type.clone());
        if let Some(cached) = self.cache.borrow().member_infos.get(&key) {
            return cached.clone();
        }
        let revision = self.cache.borrow().revision();
        let value = member::member_infos(self, prefix_type);
        self.cache.publish_if_complete(revision, |cache| {
            cache.member_infos.insert(key, value.clone());
        });
        value
    }
    /// The specified-key member of a prefix type (first match).
    pub fn member_info(
        &self,
        prefix_type: &LuaType,
        key: &LuaMemberKey,
    ) -> Option<member::MemberInfo> {
        let cache_key = (self.file_id(), prefix_type.clone(), key.clone());
        if let Some(value) = self.cache.borrow().member_info.get(&cache_key) {
            return value.clone();
        }
        let revision = self.cache.borrow().revision();
        let value = member::member_info(self, prefix_type, key);
        self.cache.publish_if_complete(revision, |cache| {
            cache.member_info.insert(cache_key, value.clone());
        });
        value
    }
    /// Replaces `TplRef` in a type with a set of generic arguments (for hover/display-layer call-site projection).
    pub fn substitute_generic_params(&self, ty: &LuaType, params: &[LuaType]) -> LuaType {
        let mut bindings = infer::unify::TplBindings::new();
        for (index, param) in params.iter().enumerate() {
            bindings.insert(GenericTplId::Type(index as u32), param.clone());
        }
        infer::unify::substitute(ty, &bindings)
    }
    /// Performs call-site projection by both class generic names (`Ref("T")`) and `TplRef`.
    pub fn substitute_generic_params_named(
        &self,
        ty: &LuaType,
        params: &[LuaType],
        names: &[SmolStr],
    ) -> LuaType {
        let mut bindings = infer::unify::TplBindings::new();
        for (index, param) in params.iter().enumerate() {
            bindings.insert(GenericTplId::Type(index as u32), param.clone());
        }
        let mut map = HashMap::new();
        for (name, param) in names.iter().zip(params.iter()) {
            map.insert(name.to_string(), param.clone());
        }
        let substituted = infer::unify::substitute(ty, &bindings);
        substitute_named_refs(&substituted, &map)
    }
    /// String-argument version of `substitute_generic_params_named` (for callers that don't directly depend on smol_str).
    pub fn substitute_generic_params_named_str(
        &self,
        ty: &LuaType,
        params: &[LuaType],
        names: &[&str],
    ) -> LuaType {
        let names = names.iter().map(SmolStr::new).collect::<Vec<_>>();
        self.substitute_generic_params_named(ty, params, &names)
    }
    /// Callee function type at a call site (generic substitution inferred from arguments; member overloads are selected by arguments first).
    pub fn inferred_call_doc_function(&self, call_syntax: LuaSyntaxId) -> Option<LuaFunctionType> {
        if let Some((fun, bindings)) = infer::infer_call_signature(self, call_syntax) {
            let bindings = bindings
                .into_iter()
                .map(|(id, ty)| (id, Self::hover_widen_const(&ty)))
                .collect();
            if let LuaType::DocFunction(fun) =
                infer::unify::substitute(&LuaType::DocFunction(Rc::new(fun)), &bindings)
            {
                return Some(fun.as_ref().clone());
            }
        }
        let tree = self.syntax_tree()?;
        let node = call_syntax.to_node_from_root(&tree.get_red_root())?;
        let call = LuaCallExpr::cast(node)?;
        let callee = call.get_prefix_expr()?;

        // Member overloads: collect the effective `@field` candidates, then select by arguments.
        if let LuaExpr::IndexExpr(index_expr) = &callee
            && let Some(prefix) = index_expr.get_prefix_expr()
            && let Some(resolved) = self.resolve_member(index_expr)
        {
            let prefix_ty = self.type_of_expr(prefix.get_syntax_id());
            let key = resolved.key.clone();
            let candidate_set = match &resolved.member_id {
                Some(member_id) => {
                    infer::callable::CallableCandidateSet::from_prefix_type_for_member(
                        self, &prefix_ty, &key, member_id,
                    )
                }
                None => {
                    infer::callable::CallableCandidateSet::from_prefix_type(self, &prefix_ty, &key)
                }
            };
            if candidate_set.candidates().len() > 1 {
                let args = call
                    .get_args_list()
                    .map(|list| {
                        list.get_args()
                            .map(|arg| {
                                infer::overload::CallArg::new(
                                    self.type_of_expr(arg.get_syntax_id()),
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let selected = candidate_set
                    .select(self, &args, call.is_colon_call(), Some(&prefix_ty))
                    .or_else(|| {
                        candidate_set.select_partial(
                            self,
                            &args,
                            call.is_colon_call(),
                            Some(&prefix_ty),
                        )
                    });
                if let Some((fun, bindings)) = selected {
                    let bindings = bindings
                        .into_iter()
                        .map(|(id, ty)| (id, Self::hover_widen_const(&ty)))
                        .collect::<HashMap<_, _>>();
                    let generic_params = fun.get_generic_params();
                    let names = generic_params
                        .iter()
                        .map(|param| SmolStr::new(param.get_name()))
                        .collect::<Vec<_>>();
                    let params = generic_params
                        .iter()
                        .enumerate()
                        .map(|(index, _)| {
                            bindings
                                .get(&GenericTplId::Type(index as u32))
                                .cloned()
                                .unwrap_or(LuaType::Unknown)
                        })
                        .collect::<Vec<_>>();
                    if let LuaType::DocFunction(substituted) = self.substitute_generic_params_named(
                        &LuaType::DocFunction(Rc::new(fun)),
                        &params,
                        &names,
                    ) {
                        return Some(substituted.as_ref().clone());
                    }
                }
            }
        }

        // When no member overload matches, fall back to the old single-callee inference (keeps the primary signature for no-match display).
        let (_, bindings) = infer::infer_call_with_bindings(self, call_syntax)?;
        let callee_ty = self.type_of_expr(callee.get_syntax_id());
        let fun = match callee_ty {
            LuaType::DocFunction(fun) => fun,
            _ => {
                if let LuaExpr::IndexExpr(index_expr) = &callee {
                    let resolved = self.resolve_member(index_expr)?;
                    let member_id = resolved.member_id?;
                    let member_file = match &member_id {
                        SemanticId::Member(key) => key.file_id,
                        _ => return None,
                    };
                    let member = self.file_facts_of(member_file)?.member_by_id(&member_id)?;
                    let value_syntax = member.value_syntax?;
                    Rc::new(self.type_of_signature_in_file(member_file, value_syntax)?)
                } else {
                    return None;
                }
            }
        };
        let bindings = bindings
            .into_iter()
            .map(|(id, ty)| (id, Self::hover_widen_const(&ty)))
            .collect::<HashMap<_, _>>();
        match infer::unify::substitute(&LuaType::DocFunction(fun), &bindings) {
            LuaType::DocFunction(f) => Some(f.as_ref().clone()),
            _ => None,
        }
    }
    /// Hover-display generic binding widening: literal arguments are shown as base types in call-site signatures
    /// (`false` -> `boolean`, `1` -> `integer`) to keep hover readable.
    pub(crate) fn hover_widen_const(ty: &LuaType) -> LuaType {
        match ty {
            LuaType::BooleanConst(_) | LuaType::DocBooleanConst(_) => LuaType::Boolean,
            _ => infer::vm::widen_const(ty),
        }
    }
    /// Call-site generic bindings (for render/hover display layers to substitute overloads by `GenericTplId::Type(i)`).
    pub fn inferred_call_bindings(
        &self,
        call_syntax: LuaSyntaxId,
    ) -> Option<HashMap<GenericTplId, LuaType>> {
        let (_, bindings) = infer::infer_call_with_bindings(self, call_syntax)?;
        Some(
            bindings
                .into_iter()
                .map(|(id, ty)| (id, Self::hover_widen_const(&ty)))
                .collect(),
        )
    }
    /// The effective specified-key member of a prefix type (first declaration per key).
    pub fn member_infos_with_key(
        &self,
        prefix_type: &LuaType,
        key: &LuaMemberKey,
    ) -> Vec<member::MemberInfo> {
        member::member_infos_with_key(self, prefix_type, key)
    }
    /// Members with the given key of a prefix type under the given collection mode.
    pub fn member_infos_with_key_mode(
        &self,
        prefix_type: &LuaType,
        key: &LuaMemberKey,
        mode: member::MemberCollectMode,
    ) -> Vec<member::MemberInfo> {
        member::member_infos_with_key_mode(self, prefix_type, key, mode)
    }
    /// Project the value of a member at the given key.
    /// Union projections include nil for known absent or optional non-nil arms;
    /// member enumeration retains declaration information without that projection.
    pub fn member_type(&self, prefix_type: &LuaType, key: &LuaMemberKey) -> Option<LuaType> {
        member::member_type(self, prefix_type, key)
    }
    /// Whether a global name is deprecated in any workspace.
    pub(crate) fn is_global_deprecated(&self, name: &str) -> bool {
        self.analysis().is_global_deprecated(name)
    }
    pub(crate) fn is_deprecated_member_name(&self, name: &str) -> bool {
        self.analysis().is_deprecated_member_name(name)
    }
    /// Flow-sensitive type of a decl at offset (assignment-flow aware: last assignment's RHS type / declaration initial type,
    /// branching merges take unions).
    pub fn type_of_decl_at(&self, decl: &SemanticId, offset: TextSize) -> LuaType {
        self.type_of_decl_at_impl(decl, offset)
    }
    pub(crate) fn type_of_decl_at_impl(&self, decl: &SemanticId, offset: TextSize) -> LuaType {
        let (start, cached) = if let Some(tree) = self.flow_tree()
            && let Some(flow_id) = tree.get_flow_id_at(offset)
        {
            let start = flow::skip_own_decl_assign(decl, &tree, flow_id, offset);
            let cached = self
                .cache
                .borrow()
                .flow_decl
                .get(&(self.view.file_id(), decl.clone(), start))
                .cloned();
            (Some(start), cached)
        } else {
            (None, None)
        };
        if let Some(cached) = cached {
            return self.sanitize_global_generic_decl(decl, cached);
        }
        let revision = self.cache.borrow().revision();
        let ty = flow::type_of_decl_at(self, decl, offset);
        if let Some(start) = start {
            self.cache.publish_if_complete(revision, |cache| {
                cache
                    .flow_decl
                    .insert((self.view.file_id(), decl.clone(), start), ty.clone());
            });
        }
        self.sanitize_global_generic_decl(decl, ty)
    }
    /// Global variables must not leak uninstantiated generic parameters from function bodies into the global scope
    /// (the `a` in `function f(x) a = x end` is unknown externally).
    pub(crate) fn sanitize_global_generic_decl(&self, decl: &SemanticId, ty: LuaType) -> LuaType {
        let SemanticId::Decl(key) = decl else {
            return ty;
        };
        let Some(decl) = self
            .analysis()
            .file_facts(key.file_id)
            .and_then(|facts| facts.decl_by_id(decl))
        else {
            return ty;
        };
        if !matches!(decl.kind, DeclKind::Global) {
            return ty;
        }
        let generic_names: HashSet<SmolStr> = self
            .analysis()
            .signatures(key.file_id)
            .map(|sigs| {
                sigs.iter()
                    .filter_map(|sig| sig.docs.as_ref())
                    .flat_map(|docs| docs.generic_params.iter().map(|g| g.name.clone()))
                    .collect()
            })
            .unwrap_or_default();
        if matches!(&ty, LuaType::Ref(id) if generic_names.contains(id.get_name())) {
            LuaType::Unknown
        } else {
            ty
        }
    }
    /// Flow-sensitive type of a member at offset (member assignment flow awareness + `---@cast t.x +T` widening).
    pub fn type_of_member_at(&self, member: &SemanticId, offset: TextSize) -> LuaType {
        self.type_of_member_at_impl(member, offset)
    }
    pub(crate) fn type_of_member_at_impl(&self, member: &SemanticId, offset: TextSize) -> LuaType {
        let key = (self.file_id(), member.clone(), offset);
        if let Some(cached) = self.cache.borrow().member_type_at.get(&key) {
            return cached.clone();
        }
        let revision = self.cache.borrow().revision();
        let ty = flow::type_of_member_at(self, member, offset);
        self.cache.publish_if_complete(revision, |cache| {
            cache.member_type_at.insert(key, ty.clone());
        });
        ty
    }
    /// Assignment contract of a member: casts apply, conditional narrowing does not.
    pub fn type_of_member_assign_target_at(
        &self,
        member: &SemanticId,
        offset: TextSize,
    ) -> LuaType {
        flow::type_of_member_assign_target_at(self, member, offset)
    }
    /// Decl type before the flow node at offset (for assignment checks: this assignment does not participate in the target type).
    pub fn type_of_decl_before_at(&self, decl: &SemanticId, offset: TextSize) -> LuaType {
        self.type_of_decl_before_at_impl(decl, offset)
    }
    pub(crate) fn type_of_decl_before_at_impl(
        &self,
        decl: &SemanticId,
        offset: TextSize,
    ) -> LuaType {
        flow::type_of_decl_before_at(self, decl, offset)
    }
    /// Assignment contract: widens inferred literals, preserves parameter and
    /// `---@type` contracts, and applies casts without conditional narrowing.
    pub fn type_of_decl_assign_target_at(&self, decl: &SemanticId, offset: TextSize) -> LuaType {
        self.type_of_decl_assign_target_at_impl(decl, offset)
    }
    pub(crate) fn type_of_decl_assign_target_at_impl(
        &self,
        decl: &SemanticId,
        offset: TextSize,
    ) -> LuaType {
        let target = flow::type_of_decl_assign_target_at(self, decl, offset);
        let inferred = self
            .file_facts()
            .and_then(|facts| facts.decl_by_id(decl))
            .is_some_and(|decl| {
                // Local assignment tracing already widens inferred initializers
                // before applying explicit casts. Widening again loses those casts.
                decl.doc_type_syntax.is_none()
                    && !matches!(decl.kind, DeclKind::Param | DeclKind::Local { .. })
            });
        if inferred {
            widen_assignment_type(target)
        } else {
            target
        }
    }
    /// Stable field type for writes and whole-table checks. Inferred literals
    /// widen; explicit field annotations keep their declared types.
    pub(crate) fn member_contract_type(
        &self,
        member: Option<&SemanticId>,
        target: LuaType,
    ) -> LuaType {
        let inferred = match member {
            Some(SemanticId::Member(key)) => self.file_facts_of(key.file_id),
            _ => None,
        }
        .and_then(|facts| facts.member_by_id(member?))
        .is_none_or(|member| {
            member.doc_type_syntax.is_none() && !matches!(member.owner, SemanticId::TypeDef(_))
        });
        if inferred {
            widen_assignment_type(target)
        } else {
            target
        }
    }
    /// Member type before the flow node at offset (for assignment checks: this member assignment does not participate in the target type).
    pub fn type_of_member_before_at(&self, member: &SemanticId, offset: TextSize) -> LuaType {
        self.type_of_member_before_at_impl(member, offset)
    }
    pub(crate) fn type_of_member_before_at_impl(
        &self,
        member: &SemanticId,
        offset: TextSize,
    ) -> LuaType {
        flow::type_of_member_before_at(self, member, offset)
    }
    /// Flow-sensitive type of an expression at offset (NameExpr / IndexExpr use flow backtracking; others use ordinary inference).
    pub fn type_of_expr_at(&self, expr_syntax: LuaSyntaxId, offset: TextSize) -> LuaType {
        self.type_of_expr_at_impl(expr_syntax, offset)
    }
    pub(crate) fn type_of_expr_at_impl(
        &self,
        expr_syntax: LuaSyntaxId,
        offset: TextSize,
    ) -> LuaType {
        if let Some(ty) = self.cached_flow_expr(expr_syntax, offset, flow::ExprCastMode::All) {
            return ty;
        }
        let Some(expr) = self
            .syntax_tree()
            .and_then(|tree| expr_syntax.to_node_from_root(&tree.get_red_root()))
            .and_then(LuaExpr::cast)
        else {
            return self.type_of_expr(expr_syntax);
        };
        self.evaluate_flow_expr(expr, offset, flow::ExprCastMode::All)
    }

    pub(super) fn type_of_member_rhs(&self, expr: LuaExpr) -> LuaType {
        let offset = expr.get_position();
        self.evaluate_flow_expr(expr, offset, flow::ExprCastMode::AsOnly)
    }

    pub(super) fn cached_member_rhs_type(&self, syntax: LuaSyntaxId) -> Option<LuaType> {
        self.cached_flow_expr(
            syntax,
            syntax.get_range().start(),
            flow::ExprCastMode::AsOnly,
        )
    }

    fn cached_flow_expr(
        &self,
        syntax: LuaSyntaxId,
        offset: TextSize,
        casts: flow::ExprCastMode,
    ) -> Option<LuaType> {
        let cache = self.cache.borrow();
        let entry = cache
            .expr_type_at
            .get(&(self.view.file_id(), syntax, offset, casts))?;
        Some(entry.get(&cache).cloned().unwrap_or(LuaType::Unknown))
    }

    fn evaluate_flow_expr(
        &self,
        expr: LuaExpr,
        offset: TextSize,
        casts: flow::ExprCastMode,
    ) -> LuaType {
        // Evaluate prefixes, operands and reaching field values on the work stack.
        // A chain of field copies can otherwise add a native frame per assignment.
        enum Task {
            Enter(LuaExpr, TextSize, flow::ExprCastMode),
            Finish(LuaExpr, TextSize, flow::ExprCastMode, u64),
        }
        let file_id = self.view.file_id();
        let root_syntax = expr.get_syntax_id();
        let _query = cache::QueryCacheScope::new(&self.cache);
        let mut pending = vec![Task::Enter(expr, offset, casts)];
        while let Some(task) = pending.pop() {
            match task {
                Task::Enter(expr, at, casts) => {
                    let key = (file_id, expr.get_syntax_id(), at, casts);
                    if self.cache.borrow().expr_type_at.contains_key(&key) {
                        continue;
                    }
                    self.cache
                        .borrow_mut()
                        .expr_type_at
                        .insert(key, cache::CacheEntry::InProgress);
                    pending.push(Task::Finish(
                        expr.clone(),
                        at,
                        casts,
                        self.cache.borrow().revision(),
                    ));
                    match expr {
                        LuaExpr::BinaryExpr(binary) => {
                            if let Some((left, right)) = binary.get_exprs() {
                                let right_pos = right.get_position();
                                let left_pos = left.get_position();
                                pending.push(Task::Enter(right, right_pos, casts));
                                pending.push(Task::Enter(left, left_pos, casts));
                            }
                        }
                        LuaExpr::IndexExpr(index) => {
                            if let Some(prefix) = index.get_prefix_expr() {
                                pending.push(Task::Enter(prefix, at, flow::ExprCastMode::All));
                            }
                        }
                        LuaExpr::ParenExpr(paren) => {
                            if let Some(inner) = paren.get_expr() {
                                let inner_pos = inner.get_position();
                                pending.push(Task::Enter(inner, inner_pos, casts));
                            }
                        }
                        LuaExpr::UnaryExpr(unary) if casts == flow::ExprCastMode::AsOnly => {
                            if let Some(inner) = unary.get_expr() {
                                let inner_pos = inner.get_position();
                                pending.push(Task::Enter(inner, inner_pos, casts));
                            }
                        }
                        _ => {}
                    }
                }
                Task::Finish(expr, at, casts, revision) => {
                    let syntax = expr.get_syntax_id();
                    let is_index = matches!(expr, LuaExpr::IndexExpr(_));
                    let ty = match flow::type_of_expr_at_node(self, &expr, at, casts) {
                        Ok(ty) => ty,
                        Err(DeferredMemberRead(rhs)) => {
                            let rhs_pos = rhs.get_position();
                            pending.push(Task::Finish(expr, at, casts, revision));
                            pending.push(Task::Enter(rhs, rhs_pos, flow::ExprCastMode::AsOnly));
                            continue;
                        }
                    };
                    let ty = if is_index {
                        let ty = type_eval::expand_alias_generic(self, &ty);
                        type_eval::eval_conditionals(self, &ty)
                    } else {
                        ty
                    };
                    let mut cache = self.cache.borrow_mut();
                    let entry = cache::CacheEntry::finish(ty, cache.is_complete(revision));
                    cache
                        .expr_type_at
                        .insert((file_id, syntax, at, casts), entry);
                }
            }
        }
        self.cached_flow_expr(root_syntax, offset, casts)
            .unwrap_or(LuaType::Unknown)
    }
    /// Resolve operators on named types through aliases and intersections.
    /// Lookup uses the operator name alone. Without the other operand, it cannot
    /// filter providers by parameter type, so distinct returns form a union.
    pub fn operator_type(&self, op_name: &str, operand: &LuaType) -> Option<LuaType> {
        let mut pending = vec![operand.clone()];
        let mut visited = HashSet::new();
        let mut results = Vec::new();
        while let Some(ty) = pending.pop() {
            let id = match ty {
                LuaType::Ref(id) | LuaType::Def(id) => id,
                LuaType::Intersection(parts) => {
                    // Push in reverse so the stack visits intersection parts left to right.
                    pending.extend(parts.get_types().iter().rev().cloned());
                    continue;
                }
                // Only named types and intersections supply declarations here.
                // Even inside an intersection, a union need not guarantee the operator.
                _ => continue,
            };
            if !visited.insert(id.clone()) {
                continue;
            }
            let Some(def) = self.type_def_of(&id) else {
                continue;
            };
            if def.kind == TypeDefKind::Alias {
                if let Some(target) = self.alias_target(&def) {
                    pending.push(target);
                }
                continue;
            }
            let Some(facts) = self.file_facts_of(def.file_id) else {
                continue;
            };
            let Some(op) = facts.operator_of(&def.id, op_name) else {
                continue;
            };
            let result = self
                .analysis()
                .doc_type_lua(def.file_id, op.returns, &def.generic_params);
            // If any provider is unresolved, fall back for the whole operator.
            if matches!(result, LuaType::Unknown) {
                return None;
            }
            results.push(result);
        }
        (!results.is_empty()).then(|| LuaType::from_vec(results))
    }

    /// All type definitions for a scope + full name (cross-file; used by checkers / inheritance chains).
    pub fn type_defs_in_scope(&self, scope: TypeScope, full_name: &str) -> TypeDefList {
        self.analysis().type_defs_in_scope(scope, full_name)
    }

    // -- base type --

    /// 类型的直接父类型模版
    pub fn base_types(&self, id: &LuaTypeDeclId) -> Vec<LuaType> {
        if let Some(cached) = self
            .cache
            .borrow()
            .type_defs
            .get(id)
            .and_then(|cache| cache.base_types.as_ref())
        {
            return cached.clone();
        }
        let mut types = Vec::new();
        for def in self.type_defs_of(id).iter() {
            if def.kind != TypeDefKind::Class {
                continue;
            }
            let Some(tree) = self.syntax_tree_of(def.file_id) else {
                continue;
            };
            let root = tree.get_red_root();
            // 具名形参在各自声明中转成位置模板, 避免合并后混用泛型名称.
            let generic_bindings = def
                .generic_params
                .iter()
                .enumerate()
                .map(|(index, param)| {
                    (
                        param.name.to_string(),
                        LuaType::TplRef(Rc::new(GenericTpl::new(
                            GenericTplId::Type(index as u32),
                            param.name.clone(),
                            None,
                            None,
                            false,
                            None,
                        ))),
                    )
                })
                .collect::<HashMap<_, _>>();
            types.extend(def.base_types.iter().filter_map(|syntax| {
                let doc_type = LuaDocType::cast(syntax.to_node_from_root(&root)?)?;
                let mut ty = project_base_type(self, def, doc_type);
                if !generic_bindings.is_empty() {
                    ty = substitute_named_refs(&ty, &generic_bindings);
                }
                (!matches!(ty, LuaType::Unknown)).then_some(ty)
            }));
        }
        self.cache
            .borrow_mut()
            .type_defs
            .entry(id.clone())
            .or_default()
            .base_types = Some(types.clone());
        types
    }

    /// 查询类型的直接父类型中的具名声明, 按声明身份去重.
    pub fn base_type_defs(&self, id: &LuaTypeDeclId) -> Vec<TypeDef> {
        let mut pending = self.base_types(id);
        pending.reverse();
        let mut defs = Vec::new();
        let mut seen = HashSet::new();
        while let Some(ty) = pending.pop() {
            let id = match ty {
                LuaType::Ref(id) | LuaType::Def(id) => id,
                LuaType::Generic(generic) => generic.get_base_type_id(),
                LuaType::Intersection(intersection) => {
                    pending.extend(intersection.get_types().iter().rev().cloned());
                    continue;
                }
                LuaType::Union(union) => {
                    pending.extend(union.iter().rev().cloned());
                    continue;
                }
                _ => continue,
            };
            if let Some(base_def) = self.type_def_of(&id)
                && seen.insert(base_def.id.clone())
            {
                defs.push(base_def);
            }
        }
        defs
    }
}

fn project_base_type(model: &SemanticModel<'_>, def: &TypeDef, doc_type: LuaDocType) -> LuaType {
    if let LuaDocType::Union(union) = &doc_type {
        return LuaType::union(
            union
                .get_types()
                .map(|ty| project_base_type(model, def, ty)),
        );
    }
    if let LuaDocType::Binary(binary) = &doc_type {
        let Some((left, right)) = binary.get_types() else {
            return LuaType::Unknown;
        };
        if binary.get_op_token().map(|op| op.get_op()) == Some(LuaTypeBinaryOperator::Intersection)
        {
            return LuaType::Intersection(Rc::new(LuaIntersectionType::new(vec![
                project_base_type(model, def, left),
                project_base_type(model, def, right),
            ])));
        }
    }
    if matches!(doc_type, LuaDocType::Object(_)) {
        return model.project_doc_type(def.file_id, doc_type.get_syntax_id(), &[]);
    }
    model.doc_type_lua_in(def.file_id, doc_type.get_syntax_id(), &def.generic_params)
}

fn widen_assignment_type(ty: LuaType) -> LuaType {
    match ty {
        LuaType::Union(union) => LuaType::union(union.iter().cloned().map(widen_assignment_type)),
        LuaType::FloatConst(_) => LuaType::Number,
        _ => infer::vm::widen_variadic_const(&ty),
    }
}

// A runtime class table can store methods. Ref cannot distinguish the
// table and its aliases from instances of the class.
// These owners can bind the class comment to a table value. Even a
// data-only class attached to an unrelated local (even a scalar) falls back.
fn may_be_bound_to_runtime_table(def: &TypeDef) -> bool {
    def.owner_syntax.is_some_and(|owner| {
        matches!(
            owner.get_kind(),
            LuaSyntaxKind::LocalStat
                | LuaSyntaxKind::AssignStat
                | LuaSyntaxKind::ReturnStat
                | LuaSyntaxKind::TableFieldAssign
                | LuaSyntaxKind::TableFieldValue
        )
    })
}

/// Removes nil from a type (used for generic for loop keys: the loop stops when the first value is nil).
fn remove_nil_from_type(ty: LuaType) -> LuaType {
    if ty.is_never() {
        return ty;
    }
    let filtered = ty.filter_components(|component| !component.is_nil());
    if filtered.is_never() {
        LuaType::Unknown
    } else {
        filtered
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use crate::{LuaGenericType, LuaMemberKey, LuaType, LuaTypeDeclId, VirtualWorkspace};

    fn named(name: &str) -> LuaType {
        LuaType::Ref(LuaTypeDeclId::global(name))
    }

    fn generic(name: &str, params: Vec<LuaType>) -> LuaType {
        LuaType::Generic(Rc::new(LuaGenericType::new(
            LuaTypeDeclId::global(name),
            params,
        )))
    }

    #[test]
    fn base_types_use_the_declaring_file_scope() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file("library.lua", "---@namespace Library\n---@class Parent<T>");
        let declaration_file = ws.def_file(
            "declaration.lua",
            r#"
            ---@namespace Library
            ---@class (file) Private<T>
            ---@class Child: Parent<string>, Library.Private<number>
            "#,
        );
        let private_file = ws.def_file(
            "private.lua",
            r#"
            ---@class (file) Private<T>
            ---@class PrivateChild: Private<number>
            "#,
        );
        let consumer_file = ws.def_file(
            "consumer.lua",
            r#"
            ---@namespace Consumer
            ---@class Parent<T>
            ---@class Private<T>
            "#,
        );
        let model = ws.analysis.semantic_model(consumer_file);
        let child = model
            .resolve_type_def_in(declaration_file, "Child")
            .unwrap();
        let private_id = LuaTypeDeclId::file(declaration_file, "Library.Private");
        assert_eq!(
            model.base_types(&child.type_decl_id()),
            vec![
                generic("Library.Parent", vec![LuaType::String]),
                LuaType::Generic(Rc::new(LuaGenericType::new(
                    private_id.clone(),
                    vec![LuaType::Number]
                ))),
            ],
        );
        let bases = model.base_type_defs(&child.type_decl_id());
        assert_eq!(bases.len(), 2);
        assert_eq!(model.type_def_ref(&bases[0]), named("Library.Parent"));
        assert_eq!(model.type_def_ref(&bases[1]), LuaType::Ref(private_id));
        let private_child = model
            .resolve_type_def_in(private_file, "PrivateChild")
            .unwrap();
        assert_eq!(
            model.base_types(&private_child.type_decl_id()),
            vec![LuaType::Generic(Rc::new(LuaGenericType::new(
                LuaTypeDeclId::file(private_file, "Private"),
                vec![LuaType::Number],
            )))],
        );
    }

    #[test]
    fn base_types_feed_existing_member_substitution() {
        let mut ws = VirtualWorkspace::new();
        let file_id = ws.def(
            r#"
            ---@class Parent<T>
            ---@field value T
            ---@class Fixed<T>: Parent<string>
            ---@class Swapped<A, B>: Parent<B>
            "#,
        );
        let model = ws.analysis.semantic_model(file_id);
        let key = LuaMemberKey::Name("value".into());
        for ty in [
            generic("Fixed", vec![LuaType::Number]),
            generic("Swapped", vec![LuaType::Number, LuaType::String]),
        ] {
            assert_eq!(model.member_info(&ty, &key).unwrap().typ, LuaType::String);
            let infos = model.member_infos(&ty);
            assert_eq!(
                infos.iter().find(|info| info.key == key).unwrap().typ,
                LuaType::String
            );
        }
        let fixed = model.resolve_type_def("Fixed").unwrap();
        assert_eq!(
            model.analysis().member_keys_of_type(file_id, fixed.id),
            vec!["value"]
        );
    }
}
