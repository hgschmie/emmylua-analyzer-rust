//! Dictionary reads can miss a key; writes may delete it with nil.
//! Explicit fields retain their declared contract in either context.
use std::cell::OnceCell;

use super::{SemanticModel, type_eval};
use crate::{LuaMemberKey, LuaType, TypeDefKind};
use emmylua_parser::{LuaAstNode, LuaIndexExpr, LuaIndexKey};

const MAX_KEY_LOOKUP_DEPTH: usize = 32;

pub(crate) fn result(model: &SemanticModel, value: &LuaType, nullable: bool) -> LuaType {
    if nullable && model.strict_table_index() && !matches!(value, LuaType::Any | LuaType::Unknown) {
        LuaType::from_vec(vec![value.clone(), LuaType::Nil])
    } else {
        value.clone()
    }
}

/// One rejected alternative per index expression, paired with the contract it failed.
pub(crate) struct KeyMismatch {
    pub expected: LuaType,
    pub actual: LuaType,
}

pub(crate) struct DictionaryWrite {
    pub targets: Vec<LuaType>,
    pub key_mismatch: Option<KeyMismatch>,
}

#[derive(Clone, Copy)]
enum LookupMode<'a> {
    Read,
    Value,
    /// Preserve ordinary value constraints while probing class alternatives.
    Write,
    /// Report a key only after all signatures of this dictionary reject it.
    WriteReportingKey(&'a OnceCell<KeyMismatch>),
}

impl LookupMode<'_> {
    /// A rejected signature normally contributes nil. When reporting a key
    /// mismatch, record it once and leave the value unconstrained instead.
    fn reject_key(self, key: &LuaType, expected: impl FnOnce() -> LuaType) -> LuaType {
        let Self::WriteReportingKey(mismatch) = self else {
            return LuaType::Nil;
        };
        mismatch.get_or_init(|| KeyMismatch {
            expected: expected(),
            actual: key.clone(),
        });
        // The key gets its own error. Do not impose a value constraint for
        // this branch or discard nil constraints from other branches.
        LuaType::Unknown
    }

    fn value(self, model: &SemanticModel, typ: &LuaType) -> LuaType {
        match self {
            Self::Read => result(model, typ, true),
            Self::Value => typ.clone(),
            Self::Write | Self::WriteReportingKey(_) => {
                LuaType::from_vec(vec![typ.clone(), LuaType::Nil])
            }
        }
    }
}

pub(crate) fn key_type(key: &LuaMemberKey) -> Option<LuaType> {
    match key {
        LuaMemberKey::Name(name) => Some(LuaType::StringConst(name.clone().into())),
        LuaMemberKey::Integer(n) => Some(LuaType::IntegerConst(*n)),
        _ => None,
    }
}

pub(crate) fn lookup(
    model: &SemanticModel,
    owner: &LuaType,
    key: &LuaType,
    nullable: bool,
) -> Option<LuaType> {
    let mode = if nullable {
        LookupMode::Read
    } else {
        LookupMode::Value
    };
    let normalized = normalized_key(key);
    lookup_inner(
        model,
        owner,
        normalized.as_ref().unwrap_or(key),
        mode,
        &mut Vec::new(),
    )
}
fn combine_values(values: Vec<LuaType>, mode: LookupMode<'_>) -> LuaType {
    if matches!(mode, LookupMode::Write | LookupMode::WriteReportingKey(_)) && values.len() > 1 {
        LuaType::Intersection(std::rc::Rc::new(crate::LuaIntersectionType::new(values)))
    } else {
        LuaType::from_vec(values)
    }
}

// Keep write constraints separate: the general compatibility checker currently
// treats target intersections as alternatives, which is unsuitable for a key
// that can select multiple required fields.
fn write_targets(typ: LuaType) -> Vec<LuaType> {
    match typ {
        LuaType::Intersection(intersection) => intersection
            .get_types()
            .iter()
            .cloned()
            .flat_map(write_targets)
            .collect(),
        typ => vec![typ],
    }
}

fn normalized_key(key: &LuaType) -> Option<LuaType> {
    match key {
        LuaType::FloatConst(value) => {
            crate::semantic_db::types::exact_integer(*value).map(LuaType::IntegerConst)
        }
        _ => None,
    }
}

fn is_standard_table(model: &SemanticModel, id: &crate::LuaTypeDeclId) -> bool {
    *id == crate::LuaTypeDeclId::global("table")
        && model
            .type_def_of(id)
            .is_none_or(|def| model.is_std_file(def.file_id))
}

fn is_class(model: &SemanticModel, owner: &LuaType) -> bool {
    let id = match owner {
        LuaType::Ref(id) | LuaType::Def(id) => id.clone(),
        LuaType::Generic(g) => g.get_base_type_id(),
        _ => return false,
    };
    model
        .type_def_of(&id)
        .is_some_and(|def| def.kind == TypeDefKind::Class)
}

fn lookup_inner(
    model: &SemanticModel,
    owner: &LuaType,
    key: &LuaType,
    mode: LookupMode<'_>,
    seen: &mut Vec<LuaType>,
) -> Option<LuaType> {
    if seen.len() >= 32 || seen.contains(owner) {
        return None;
    }
    seen.push(owner.clone());
    // Only ordinary dictionaries distribute key unions. Nominal classes and
    // explicit __index functions retain their own lookup contracts.
    let dictionary = matches!(owner, LuaType::TableGeneric(_) | LuaType::Object(_))
        || matches!(owner, LuaType::Generic(g) if is_standard_table(model, &g.get_base_type_id()));
    if dictionary {
        let value = lookup_keys(model, owner, key, mode, seen, &mut Vec::new());
        seen.pop();
        return value;
    }
    // One parent rejecting a key does not imply the whole class rejects it.
    let mode = if matches!(mode, LookupMode::WriteReportingKey(_)) && is_class(model, owner) {
        LookupMode::Write
    } else {
        mode
    };
    let value = lookup_atomic(model, owner, key, mode, seen);
    seen.pop();
    value
}

fn lookup_keys(
    model: &SemanticModel,
    owner: &LuaType,
    key: &LuaType,
    mode: LookupMode<'_>,
    owners: &mut Vec<LuaType>,
    keys: &mut Vec<LuaType>,
) -> Option<LuaType> {
    if keys.len() >= MAX_KEY_LOOKUP_DEPTH || keys.contains(key) {
        return Some(LuaType::Unknown);
    }
    keys.push(key.clone());
    let homogeneous = match owner {
        LuaType::TableGeneric(params) if params.len() == 2 => Some((&params[0], &params[1])),
        LuaType::Generic(g)
            if is_standard_table(model, &g.get_base_type_id()) && g.get_params().len() == 2 =>
        {
            Some((&g.get_params()[0], &g.get_params()[1]))
        }
        LuaType::Object(object)
            if object.get_fields().is_empty() && object.get_index_access().len() == 1 =>
        {
            object.get_index_access().first().map(|(k, v)| (k, v))
        }
        _ => None,
    };
    let expanded = match key {
        LuaType::Ref(id) | LuaType::Def(id) => model
            .type_def_of(id)
            .filter(|def| def.kind == TypeDefKind::Alias)
            .and_then(|def| model.alias_target(&def)),
        LuaType::Generic(_) => {
            let expanded = type_eval::expand_alias_generic(model, key);
            (expanded != *key).then_some(expanded)
        }
        LuaType::MultiLineUnion(union) => Some(union.to_union()),
        _ => None,
    };
    let value = if *key == LuaType::Nil {
        Some(LuaType::Nil)
    } else if let LuaType::Union(union) = key {
        // Nil and never cannot select a value slot. A write must satisfy
        // the constraint from every non-nil key that remains.
        let values = union
            .into_vec()
            .iter()
            .filter(|key| match mode {
                LookupMode::Write | LookupMode::WriteReportingKey(_) => {
                    !is_nil_only_key(model, key, 0)
                }
                _ => true,
            })
            // A missing field without a signature permits only deletion.
            // A rejected signature has already selected its own constraint.
            .map(|key| lookup_keys(model, owner, key, mode, owners, keys).unwrap_or(LuaType::Nil))
            .collect::<Vec<_>>();
        Some(if values.is_empty() {
            // Preserve the pure-nil-key contract, including nil assignment.
            LuaType::Nil
        } else {
            combine_values(values, mode)
        })
    } else if let Some(expanded) = expanded {
        // Keep an exact alias match as one signature check. Expanding thousands
        // of literal keys and rechecking each against that alias is quadratic.
        // Still inspect the alias for nil and bound recursively growing generics.
        if let Some((declared, value)) = homogeneous
            && (declared == key || matches!(declared, LuaType::Any | LuaType::Unknown))
        {
            match key_nil_status(model, &expanded, keys) {
                None => Some(LuaType::Unknown),
                Some(true) => Some(LuaType::from_vec(vec![
                    mode.value(model, value),
                    LuaType::Nil,
                ])),
                Some(false) => Some(mode.value(model, value)),
            }
        } else {
            lookup_keys(model, owner, &expanded, mode, owners, keys)
        }
    } else {
        lookup_atomic(model, owner, key, mode, owners)
    };
    keys.pop();
    value
}

fn is_nil_only_key(model: &SemanticModel, key: &LuaType, depth: usize) -> bool {
    // Match lookup_keys' recursion bound. An unresolved key must retain its
    // constraint rather than being assumed to be nil.
    if depth >= MAX_KEY_LOOKUP_DEPTH {
        return false;
    }
    match key {
        LuaType::Nil | LuaType::Never => true,
        LuaType::Ref(id) | LuaType::Def(id) => model
            .type_def_of(id)
            .filter(|def| def.kind == TypeDefKind::Alias)
            .and_then(|def| model.alias_target(&def))
            .is_some_and(|target| is_nil_only_key(model, &target, depth + 1)),
        LuaType::Generic(_) => {
            let target = type_eval::expand_alias_generic(model, key);
            target != *key && is_nil_only_key(model, &target, depth + 1)
        }
        LuaType::Union(union) => union
            .into_vec()
            .iter()
            .all(|key| is_nil_only_key(model, key, depth + 1)),
        LuaType::MultiLineUnion(union) => is_nil_only_key(model, &union.to_union(), depth + 1),
        _ => false,
    }
}

fn key_nil_status(model: &SemanticModel, key: &LuaType, seen: &mut Vec<LuaType>) -> Option<bool> {
    if seen.len() >= MAX_KEY_LOOKUP_DEPTH || seen.contains(key) {
        return None;
    }
    seen.push(key.clone());
    let result = match key {
        LuaType::Nil => Some(true),
        LuaType::Ref(id) | LuaType::Def(id) => match model
            .type_def_of(id)
            .filter(|def| def.kind == TypeDefKind::Alias)
            .and_then(|def| model.alias_target(&def))
        {
            Some(target) => key_nil_status(model, &target, seen),
            None => Some(false),
        },
        LuaType::Generic(_) => {
            let target = type_eval::expand_alias_generic(model, key);
            if target == *key {
                Some(false)
            } else {
                key_nil_status(model, &target, seen)
            }
        }
        LuaType::Union(union) => union.into_vec().iter().try_fold(false, |nullable, key| {
            key_nil_status(model, key, seen).map(|branch| nullable || branch)
        }),
        LuaType::MultiLineUnion(union) => key_nil_status(model, &union.to_union(), seen),
        _ => Some(false),
    };
    seen.pop();
    result
}

fn lookup_atomic(
    model: &SemanticModel,
    owner: &LuaType,
    key: &LuaType,
    mode: LookupMode<'_>,
    seen: &mut Vec<LuaType>,
) -> Option<LuaType> {
    match owner {
        LuaType::TableGeneric(params) if params.len() == 2 => {
            Some(signature(model, &params[0], &params[1], key, mode))
        }
        LuaType::Generic(generic)
            if is_standard_table(model, &generic.get_base_type_id())
                && generic.get_params().len() == 2 =>
        {
            let params = generic.get_params();
            Some(signature(model, &params[0], &params[1], key, mode))
        }
        LuaType::Object(object) => {
            if let Some(member_key) = type_eval::member_key_from_literal(key)
                && let Some(value) = object.get_fields().get(&member_key)
            {
                Some(value.clone())
            } else if object.get_index_access().is_empty() {
                None
            } else {
                let mut values: Vec<_> = object
                    .get_index_access()
                    .iter()
                    .filter(|(declared, _)| super::type_check::is_compatible(model, key, declared))
                    .map(|(_, value)| mode.value(model, value))
                    .collect();
                for (field, value) in object.get_fields() {
                    if let Some(field_key) = key_type(field)
                        && super::type_check::is_compatible(model, &field_key, key)
                        && !values.contains(value)
                    {
                        values.push(value.clone());
                    }
                }
                Some(if values.is_empty() {
                    mode.reject_key(key, || {
                        let signatures = object.get_index_access().iter().map(|(k, _)| k.clone());
                        let mut fields: Vec<_> = object.get_fields().keys().collect();
                        fields.sort_unstable();
                        LuaType::from_vec(
                            signatures
                                .chain(fields.into_iter().filter_map(key_type))
                                .collect(),
                        )
                    })
                } else {
                    combine_values(values, mode)
                })
            }
        }
        LuaType::Ref(id) | LuaType::Def(id) => {
            let def = model.type_def_of(id)?;
            match def.kind {
                TypeDefKind::Alias => model
                    .alias_target(&def)
                    .and_then(|target| lookup_inner(model, &target, key, mode, seen)),
                TypeDefKind::Class => lookup_inherited(model, owner, key, mode, seen),
                TypeDefKind::Enum => None,
            }
        }
        LuaType::Generic(_) => {
            let target = type_eval::expand_alias_generic(model, owner);
            if target == *owner {
                lookup_inherited(model, owner, key, mode, seen)
            } else {
                lookup_inner(model, &target, key, mode, seen)
            }
        }
        LuaType::Union(union) => {
            // A dictionary projection cannot silently discard another receiver
            // contract. Let ordinary member/directional lookup handle mixed unions.
            let values: Vec<_> = union
                .into_vec()
                .iter()
                .filter(|owner| !owner.is_nil())
                .map(|owner| lookup_inner(model, owner, key, mode, seen))
                .collect::<Option<Vec<_>>>()?;
            (!values.is_empty()).then(|| combine_values(values, mode))
        }
        _ => None,
    }
}
fn lookup_inherited(
    model: &SemanticModel,
    owner: &LuaType,
    key: &LuaType,
    mode: LookupMode,
    seen: &mut Vec<LuaType>,
) -> Option<LuaType> {
    let id = match owner {
        LuaType::Ref(id) | LuaType::Def(id) => id.clone(),
        LuaType::Generic(generic) => generic.get_base_type_id(),
        _ => return None,
    };
    if !model
        .type_def_of(&id)
        .is_some_and(|def| def.kind == TypeDefKind::Class)
    {
        return None;
    }
    let contracts = super::inherited_index::dictionaries(model, owner);
    if contracts.is_empty() || super::inherited_index::lookup(model, owner, key).is_none() {
        return None;
    }
    // Preserve explicit fields before considering open dictionary entries. Use
    // enumeration here: member_info itself calls dictionary lookup.
    if let Some(member_key) = type_eval::member_key_from_literal(key)
        && super::member::member_infos(model, owner)
            .iter()
            .any(|member| member.key == member_key)
    {
        return None;
    }
    let values: Vec<_> = contracts
        .iter()
        .filter_map(|contract| lookup_inner(model, contract, key, mode, seen))
        .collect();
    (!values.is_empty()).then(|| LuaType::from_vec(values))
}

fn signature(
    model: &SemanticModel,
    declared: &LuaType,
    value: &LuaType,
    key: &LuaType,
    mode: LookupMode<'_>,
) -> LuaType {
    let revision = model.cache.borrow().revision();
    let compatible = super::type_check::is_compatible(model, key, declared);
    if !model.cache.borrow().is_complete(revision) {
        // An unfinished alias query does not prove that the key is absent.
        LuaType::Unknown
    } else if compatible {
        mode.value(model, value)
    } else {
        mode.reject_key(key, || declared.clone())
    }
}

impl SemanticModel<'_> {
    pub fn dictionary_index_type(&self, index: &LuaIndexExpr, nullable: bool) -> Option<LuaType> {
        let mode = if nullable {
            LookupMode::Read
        } else {
            LookupMode::Value
        };
        self.dictionary_index_type_with_mode(index, mode)
    }

    pub(crate) fn dictionary_index_write(&self, index: &LuaIndexExpr) -> Option<DictionaryWrite> {
        let mismatch = OnceCell::new();
        let value =
            self.dictionary_index_type_with_mode(index, LookupMode::WriteReportingKey(&mismatch))?;
        Some(DictionaryWrite {
            targets: write_targets(value),
            key_mismatch: mismatch.into_inner(),
        })
    }

    fn dictionary_index_type_with_mode(
        &self,
        index: &LuaIndexExpr,
        mode: LookupMode<'_>,
    ) -> Option<LuaType> {
        let prefix = index.get_prefix_expr()?;
        let prefix = self.type_of_expr_at(prefix.get_syntax_id(), prefix.get_position());
        let key = match index.get_index_key()? {
            LuaIndexKey::Name(n) => {
                LuaType::StringConst(smol_str::SmolStr::new(n.get_name_text()).into())
            }
            LuaIndexKey::String(s) => {
                LuaType::StringConst(smol_str::SmolStr::new(s.get_value()).into())
            }
            LuaIndexKey::Integer(n) => match n.get_number_value() {
                emmylua_parser::NumberResult::Int(n) => LuaType::IntegerConst(n),
                emmylua_parser::NumberResult::Uint(n) => i64::try_from(n)
                    .map(LuaType::IntegerConst)
                    .unwrap_or(LuaType::Integer),
                emmylua_parser::NumberResult::Float(n) => {
                    crate::semantic_db::types::exact_integer(n)
                        .map(LuaType::IntegerConst)
                        .unwrap_or(LuaType::FloatConst(n))
                }
                _ => return None,
            },
            LuaIndexKey::Expr(expr) => {
                self.type_of_expr_at(expr.get_syntax_id(), expr.get_position())
            }
            _ => return None,
        };
        let normalized = normalized_key(&key);
        lookup_inner(
            self,
            &prefix,
            normalized.as_ref().unwrap_or(&key),
            mode,
            &mut Vec::new(),
        )
    }
}

#[cfg(test)]
#[test]
fn dictionary_named_table_requires_standard_identity() {
    let mut ws = crate::VirtualWorkspace::new();
    let file = ws.def("---@class table<K,V>\n---@field fixed string");
    let owner = ws.ty("table<integer,boolean>");
    let model = ws.analysis.semantic_model(file);
    assert_eq!(lookup(&model, &owner, &LuaType::Integer, false), None);
}

#[cfg(test)]
#[test]
fn dictionary_dynamic_object_keys_include_fields_and_protect_writes() {
    let mut ws = crate::VirtualWorkspace::new();
    let mut config = ws.get_emmyrc();
    config.strict.table_index = true;
    ws.update_emmyrc(config);
    let file = ws.def("");
    let owner = ws.ty("{required:string,[string]:number}");
    let model = ws.analysis.semantic_model(file);
    assert_eq!(
        lookup(&model, &owner, &LuaType::String, true),
        Some(LuaType::from_vec(vec![
            LuaType::String,
            LuaType::Number,
            LuaType::Nil
        ]))
    );
    let target = lookup_inner(
        &model,
        &owner,
        &LuaType::String,
        LookupMode::Write,
        &mut Vec::new(),
    )
    .unwrap();
    assert!(
        !write_targets(target.clone())
            .iter()
            .all(|target| super::type_check::is_compatible(&model, &LuaType::Nil, target))
    );
    assert!(
        !write_targets(target)
            .iter()
            .all(|target| super::type_check::is_compatible(&model, &LuaType::String, target))
    );
    assert_eq!(
        lookup(
            &model,
            &owner,
            &LuaType::StringConst(smol_str::SmolStr::new("required").into()),
            true
        ),
        Some(LuaType::String)
    );
}
