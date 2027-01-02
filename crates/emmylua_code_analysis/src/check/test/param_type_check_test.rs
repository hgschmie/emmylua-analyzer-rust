#[cfg(test)]
mod inline_assertion_arguments {
    use crate::DiagnosticCode;
    use crate::check::test::check_source;

    fn diagnostics(source: &str) -> Vec<crate::check::checker::Diagnostic> {
        check_source(source)
            .into_iter()
            .filter(|d| {
                matches!(
                    d.code,
                    DiagnosticCode::ParamTypeMismatch
                        | DiagnosticCode::AssignTypeMismatch
                        | DiagnosticCode::MissingFields
                        | DiagnosticCode::InjectField
                )
            })
            .collect()
    }

    #[test]
    fn repeated_results_check_one_variadic_slot_after_receiver_alignment() {
        let source = r#"
            ---@class Receiver
            local R = {}
            ---@param first string
            ---@param ... integer
            function R:check(first, ...) end
            ---@param ... string
            local function forward(...)
                R:check(...)
                R.check(R, ...)
            end
        "#;
        let diagnostics = check_source(source);
        let mut ranges: Vec<_> = diagnostics
            .iter()
            .filter(|d| d.code == DiagnosticCode::ParamTypeMismatch)
            .map(|d| u32::from(d.range.start()) as usize)
            .collect();
        ranges.sort_unstable();
        assert_eq!(
            ranges,
            [
                source.find("R:check(...)").unwrap() + 8,
                source.find("R.check(R, ...)").unwrap() + 11
            ],
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn nested_call_checks_individual_result_slots() {
        let source = r#"
            ---@return integer, string
            local function pair() return 1, "end" end
            ---@return integer?, integer
            local function maybe() return nil, 2 end
            ---@param start integer
            ---@param finish? integer
            local function slice(start, finish) end
            slice(pair())
            slice(maybe())
            slice((pair()))
            slice(pair(), 2)
            slice(1, pair())
            ---@param ... integer
            local function numbers(...) end
            numbers(pair())
            ---@param ... integer
            local function forward(...) numbers(...) end
        "#;
        let diagnostics = check_source(source);
        let mut mismatches: Vec<_> = diagnostics
            .iter()
            .filter(|d| d.code == DiagnosticCode::ParamTypeMismatch)
            .collect();
        mismatches.sort_by_key(|d| d.range.start());
        assert_eq!(mismatches.len(), 3, "{mismatches:#?}");
        assert_eq!(
            u32::from(mismatches[0].range.start()) as usize,
            source.find("slice(pair())").unwrap() + 6
        );
        assert!(mismatches[0].message.contains("string"), "{mismatches:#?}");
        assert_eq!(
            u32::from(mismatches[1].range.start()) as usize,
            source.find("slice(maybe())").unwrap() + 6
        );
        assert!(
            mismatches[1].message.contains("integer?"),
            "{mismatches:#?}"
        );
        assert!(
            !mismatches[1].message.contains("(integer?"),
            "{mismatches:#?}"
        );
        assert_eq!(
            u32::from(mismatches[2].range.start()) as usize,
            source.find("numbers(pair())").unwrap() + 8
        );
    }

    // 普通联合参数接受其中的具体类型, 保留返回信息并拒绝不属于联合的实参.
    #[test]
    fn test_asserted_table_arguments_use_asserted_contract() {
        let source = r#"
        ---@class Message
        ---@field text string
        ---@param message Message
        local function accept(message) end
        ---@type string?
        local maybe
        accept({text = maybe} --[[@as Message]])
        accept({unexpected = true} --[[@as Message]])
        accept(({} --[[@as Message]]))
        accept(({}) --[[@as Message]])
        accept((({} --[[@as integer]]) --[[@as Message]]))
        "#;
        let result = diagnostics(source);
        assert!(result.is_empty(), "{result:#?}");
    }

    #[test]
    fn test_assertions_do_not_hide_other_argument_errors() {
        let source = r#"
        ---@class Message
        ---@field text string
        ---@param message Message
        ---@param count integer
        local function accept(message, count) end
        accept({} --[[@as Message]], 'wrong')
        "#;
        let result = diagnostics(source);
        assert_eq!(result.len(), 1, "{result:#?}");
        assert_eq!(result[0].code, DiagnosticCode::ParamTypeMismatch);
        assert!(result[0].message.contains("integer"), "{result:#?}");
    }

    #[test]
    fn test_asserted_argument_does_not_cast_siblings_or_nested_calls() {
        for call in [
            "accept({} --[[@as Message]], 'wrong')",
            "accept({text = integer_only('wrong')} --[[@as Message]], {} --[[@as Message]])",
            "integer_only({text = integer_only('wrong')} --[[@as integer]])",
        ] {
            let source = format!(
                r#"
            ---@class Message
            ---@field text string
            ---@param first Message
            ---@param second Message
            local function accept(first, second) end
            ---@param n integer
            local function integer_only(n) return n end
            {call}
            "#
            );
            let result = diagnostics(&source);
            assert_eq!(result.len(), 1, "{call}: {result:#?}");
            assert_eq!(result[0].code, DiagnosticCode::ParamTypeMismatch);
        }
    }

    #[test]
    fn test_incompatible_asserted_contract_is_still_rejected() {
        let source = r#"
        ---@class Message
        ---@field text string
        ---@param count integer
        local function accept(count) end
        accept({text = 'message'} --[[@as Message]])
        "#;
        let result = diagnostics(source);
        assert_eq!(result.len(), 1, "{result:#?}");
        assert_eq!(result[0].code, DiagnosticCode::ParamTypeMismatch);
    }

    #[test]
    fn test_asserted_arguments_in_methods_generics_and_variadics() {
        let source = r#"
        ---@class Message
        ---@field text string
        local methods = {}
        ---@param message Message
        function methods:accept(message) end
        ---@param ... Message
        local function accept_many(...) end
        ---@generic T
        ---@param value T
        ---@return T
        local function identity(value) return value end
        methods:accept({} --[[@as Message]])
        accept_many({} --[[@as Message]], {} --[[@as Message]])
        methods:accept(identity({} --[[@as Message]]))
        "#;
        assert!(diagnostics(source).is_empty(), "{:#?}", diagnostics(source));
    }

    #[test]
    fn test_unasserted_and_incompatible_contracts_still_report_errors() {
        for argument in ["{}", "{text = false}", "{} --[[@as integer]]"] {
            let source = format!(
                r#"
            ---@class Message
            ---@field text string
            ---@param message Message
            local function accept(message) end
            accept({argument})
            "#
            );
            assert!(!diagnostics(&source).is_empty(), "{argument}");
        }
    }

    #[test]
    fn test_asserted_argument_cache_preserves_nullable_contract() {
        use emmylua_parser::{LuaAstNode, LuaCallExpr};
        let mut ws = crate::VirtualWorkspace::new();
        let file = ws.def(
            r#"
            ---@class Message
            ---@field text string
            ---@param message Message?
            local function accept(message) end
            accept({} --[[@as Message?]])
        "#,
        );
        let model = ws.analysis.semantic_model(file);
        let call = model
            .chunk()
            .unwrap()
            .descendants::<LuaCallExpr>()
            .next()
            .unwrap();
        let analysis = model.call_site_analysis(&call);
        assert_eq!(analysis.arg_types, vec![ws.ty("Message?")]);
    }
    #[test]
    fn asserted_variadic_fields_preserve_later_argument_errors() {
        for annotation in ["Message", "[Message, Message]..."] {
            for callee in ["accept(", "pcall(accept, "] {
                for (arguments, valid) in [
                    (
                        "{text=false} --[[@as Message]], {text=1} --[[@as Message]]",
                        true,
                    ),
                    ("{} --[[@as Message]], false", false),
                    ("{} --[[@as Message]], {text=false}", false),
                    ("{} --[[@as Message]], {} --[[@as integer]]", false),
                ] {
                    let source = format!(
                        "---@class Message\n---@field text string\n---@param ... {annotation}\nlocal function accept(...) end\n{callee}{arguments})"
                    );
                    let result = diagnostics(&source);
                    assert_eq!(
                        result.is_empty(),
                        valid,
                        "{annotation}, {callee}, {arguments}: {result:#?}"
                    );
                    if !valid {
                        assert!(
                            result
                                .iter()
                                .all(|d| d.code == DiagnosticCode::ParamTypeMismatch
                                    || d.code == DiagnosticCode::AssignTypeMismatch),
                            "{result:#?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn assertions_do_not_skip_unknown_or_unasserted_siblings() {
        for value in ["nil", "false", "{text=false}"] {
            let source = format!(
                "---@class Message\n---@field text string\n---@param first Message\n---@param second Message\nlocal function accept(first, second) end\naccept({{}} --[[@as Message]], {value})"
            );
            let result = diagnostics(&source);
            let start = source.rfind(value).unwrap();
            assert!(!result.is_empty(), "{value}");
            assert!(
                result.iter().all(|diagnostic| {
                    diagnostic.code != DiagnosticCode::MissingFields
                        && usize::from(diagnostic.range.start()) >= start
                        && usize::from(diagnostic.range.end()) <= start + value.len()
                }),
                "{value}: {result:#?}"
            );
        }
    }
}

#[cfg(test)]
mod test {
    use crate::CheckConfig;
    use crate::check;
    use std::{ops::Deref, sync::Arc};

    use emmylua_parser::{LuaAstNode, LuaCallExpr, LuaIndexExpr};
    use lsp_types::{Diagnostic, DiagnosticSeverity, NumberOrString};
    use tokio_util::sync::CancellationToken;

    use crate::check::test::{check_source, check_source_with_emmyrc};
    use crate::{DiagnosticCode, Emmyrc, LuaType, VirtualWorkspace};

    #[test]
    fn constrained_array_literal_from_another_file_binds_the_result() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_file(
            "rows.lua",
            r#"
            ---@class Row
            ---@field name string
            ---@type Row
            local row = {name = 'one'}
            return { row, row }
        "#,
        );
        ws.def(
            r#"
            ---@generic T: table
            ---@param entries T[]
            ---@return T
            function first_row(entries) end
            rows = require("rows")
        "#,
        );
        assert_eq!(ws.expr_ty("first_row(rows)"), ws.ty("Row"));
        assert!(ws.has_no_diagnostic(DiagnosticCode::ParamTypeMismatch, "first_row(rows)"));
        ws.def_file("numbers.lua", "return { 1, 2 }");
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"first_row(require("numbers"))"#
        ));
    }

    #[test]
    fn constrained_array_literal_inline_and_empty_elements() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@generic T: table
            ---@param entries T[]
            ---@return T
            function first_row(entries) end
        "#,
        );
        let name = ws.expr_ty(r#"first_row({ { name = "one" } }).name"#);
        assert!(name.is_string(), "{name:?}");
        assert!(ws.has_no_diagnostic(DiagnosticCode::ParamTypeMismatch, "first_row {}"));
        assert_eq!(ws.expr_ty("first_row {}"), LuaType::Unknown);
    }

    #[test]
    fn constrained_array_literal_optional_parameters_keep_the_element_type() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@class Row
            ---@field name string
            ---@type Row
            item = { name = "one" }
            ---@generic T: table
            ---@param entries T[]?
            ---@return T
            function nullable(entries) end
            ---@generic T: table
            ---@param entries? T[]
            ---@return T
            function optional(entries) end
        "#,
        );
        let code = DiagnosticCode::ParamTypeMismatch;
        for function in ["optional", "nullable"] {
            let call = format!("{function}({{item}})");
            assert_eq!(ws.expr_ty(&call), ws.ty("Row"), "{call}");
            assert!(ws.has_no_diagnostic(code, &call), "{call}");
            assert!(!ws.has_no_diagnostic(code, &format!("{function}({{item,1}})")));
            assert!(ws.has_no_diagnostic(code, &format!("{function}(nil)")));
            assert!(ws.has_no_diagnostic(code, &format!("{function}()")));
        }
    }

    #[test]
    fn constrained_array_literal_keeps_named_fields_out_of_the_element_type() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@class Row
            ---@field name string
            ---@type Row
            item = {name = "one"}
            ---@generic T: table
            ---@param items T[]?
            ---@return T
            function first_row(items) end
            ---@generic T: Row
            ---@param items T[]?
            function require_rows(items) end
        "#,
        );
        let mixed = "first_row({item, name = 1})";
        assert_eq!(ws.expr_ty(mixed), ws.ty("Row"));
        // Structural validation still rejects a named field in an array.
        let code = DiagnosticCode::ParamTypeMismatch;
        assert!(!ws.has_no_diagnostic(code, mixed));
        assert!(!ws.has_no_diagnostic(code, "require_rows({{other=1}})"));
    }

    #[test]
    fn constrained_array_literal_arguments() {
        let source = r#"
            ---@class Config
            ---@field enabled boolean
            local util = {}
            ---@generic T: table
            ---@param entries T[]
            ---@return T
            function util.merge(entries) end

            ---@param parent Config?
            local function configure(parent)
                ---@type Config
                local defaults = { enabled = true }
                util.merge { defaults, parent }
                if not parent then return defaults end
                local entries = { defaults, parent }
                util.merge(entries)
                util.merge { parent }
                util.merge { defaults, 1 }
                util.merge { false }
                return util.merge { defaults, parent }
            end
        "#;
        let mut ws = VirtualWorkspace::new();
        let file = ws.def(source);
        let model = ws.analysis.semantic_model(file);
        let guarded = model
            .chunk()
            .unwrap()
            .descendants::<LuaCallExpr>()
            .filter(|call| call.syntax().text() == "util.merge { defaults, parent }")
            .last()
            .unwrap();
        let guarded_type = model.type_of_expr(guarded.get_syntax_id());
        // Error recovery preserves the actual elements of the invalid call.
        // The diagnostic assertions below still require a mismatch here.
        let rejected = model
            .chunk()
            .unwrap()
            .descendants::<LuaCallExpr>()
            .find(|call| call.syntax().text() == "util.merge { defaults, 1 }")
            .unwrap();
        assert_eq!(
            model.type_of_expr(rejected.get_syntax_id()),
            ws.ty("Config|integer")
        );
        assert_eq!(guarded_type, ws.ty("Config"));
        let diagnostics = check_source(source);
        let mismatches: Vec<_> = diagnostics
            .iter()
            .filter(|d| d.code == DiagnosticCode::ParamTypeMismatch)
            .map(|d| u32::from(d.range.start()) as usize)
            .collect();
        // The identical guarded call appears later and must remain clean.
        let expected = ["{ defaults, parent }", "{ defaults, 1 }", "{ false }"]
            .map(|text| source.find(text).unwrap());
        assert_eq!(mismatches, expected, "{diagnostics:#?}");
    }

    // 普通联合参数接受其中的具体类型, 保留返回信息并拒绝不属于联合的实参.
    #[test]
    fn test_concrete_union_argument_preserves_return() {
        let mut ws = VirtualWorkspace::new();
        let file = ws.def(
            r#"
            local M = {}
            ---@param value string | integer
            ---@return string
            function M.normalize(value) return '' end

            ---@param value string
            local function consume(value) end
            ---@param value? string
            function M.fill(value)
                if not value then
                    value = M.normalize(1)
                end
                consume(value)
            end

            local text = M.normalize('name')
            local invalid = M.normalize(true)
            return M, text, invalid
            "#,
        );
        let model = ws.analysis.semantic_model(file);
        for call in model.chunk().unwrap().descendants::<LuaCallExpr>() {
            let source = call.syntax().text().to_string();
            if source.starts_with("M.normalize(") {
                assert_eq!(
                    model.type_of_expr(call.get_syntax_id()),
                    if source == "M.normalize(true)" {
                        LuaType::Unknown
                    } else {
                        LuaType::String
                    },
                    "{source}"
                );
            }
        }
        let diagnostics = ws
            .analysis
            .diagnose_file(file, CancellationToken::new())
            .unwrap();
        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| matches!(&diagnostic.code,
                    Some(NumberOrString::String(code)) if code == "param-type-mismatch"))
                .count(),
            1,
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn optional_constrained_argument_handles_aliases_and_existing_bindings() {
        let source = r#"
            ---@class Parent
            ---@field name string
            ---@class Child: Parent
            ---@field value integer
            ---@alias MaybeChild Child?
            local api = {}
            ---@generic T: Parent
            ---@param obj T
            ---@return T
            function api.copy(obj) return obj end
            ---@generic T: Parent
            ---@param list T[]
            ---@param obj T
            ---@return T
            function api.take(list, obj) return obj end
            ---@generic T: Parent?
            ---@param obj T
            ---@return T
            function api.accept(obj) return obj end
            ---@param input MaybeChild
            ---@param plain Child?
            ---@param mixed Child|string|nil
            ---@param list Child[]
            local function run(input, plain, mixed, list)
                api.copy(input)
                api.take(list, input)
                api.take(list, plain)
                api.copy(mixed)
                api.accept(plain)
            end
        "#;
        let mut ws = VirtualWorkspace::new();
        let file = ws.def(source);
        let model = ws.analysis.semantic_model(file);
        let calls: Vec<_> = model
            .chunk()
            .unwrap()
            .descendants::<LuaCallExpr>()
            .map(|call| model.type_of_expr(call.get_syntax_id()))
            .collect();
        assert_eq!(calls.len(), 5);
        let expected = ws.ty("Child?");
        // The mixed input (call 3) violates more than nil and cannot recover.
        assert_eq!(calls[3], LuaType::Unknown);
        for i in [0, 1, 2, 4] {
            assert_eq!(calls[i], expected, "call {i}: {calls:?}");
        }
        let diagnostics = check_source(source);
        let mismatches: Vec<_> = diagnostics
            .iter()
            .filter(|d| {
                matches!(
                    d.code,
                    DiagnosticCode::ParamTypeMismatch | DiagnosticCode::GenericConstraintMismatch
                )
            })
            .map(|d| source[d.range].trim_matches(['(', ')']))
            .collect();
        assert_eq!(
            mismatches,
            ["input", "input", "plain", "mixed"],
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn optional_constrained_argument_retains_substituted_bound() {
        let mut ws = VirtualWorkspace::new();
        let source = r#"
            ---@class Parent
            ---@field name string
            ---@class Child: Parent
            ---@field value integer
            local api = {}
            ---@generic K, T: K
            ---@param sample K
            ---@param obj T
            ---@return T
            function api.bind(sample, obj) return obj end
            ---@param sample Parent
            ---@param obj Child?
            local function run(sample, obj)
                return api.bind(sample, obj)
            end
        "#;
        let file = ws.def(source);
        let model = ws.analysis.semantic_model(file);
        let call = model
            .chunk()
            .unwrap()
            .descendants::<LuaCallExpr>()
            .next()
            .unwrap();
        let result = model.type_of_expr(call.get_syntax_id());
        assert_eq!(result, ws.ty("Child?"));
        let diagnostics = check_source(source);
        assert!(
            diagnostics
                .iter()
                .any(|d| d.code == DiagnosticCode::ParamTypeMismatch && &source[d.range] == "obj"),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn optional_constrained_arguments_keep_consistent_bindings() {
        let source = r#"
            ---@class Parent
            ---@field name string
            ---@class Child: Parent
            ---@field value integer
            ---@class Other: Parent
            ---@field text string
            local api = {}
            ---@generic T: Parent
            ---@param a T
            ---@param b T
            ---@return T
            function api.both(a,b) return a end
            ---@generic T: Parent
            ---@param list T[]
            ---@param obj T
            ---@return T
            function api.take(list,obj) return obj end
            ---@generic T: Parent
            ---@param obj T
            ---@param list T[]
            ---@return T
            function api.reverse(obj,list) return obj end
            ---@generic T: Parent
            ---@param obj T
            function api.one(obj) end
            ---@param input Child?
            ---@param children Child[]
            ---@param parents Parent[]
            ---@param other Other?
            ---@param mixed Child|string
            local function run(input,children,parents,other,mixed)
                api.both(input,input)
                api.take(parents,input)
                api.reverse(input,children)
                api.take(children,other)
                api.one(mixed)
            end
        "#;
        let mut ws = VirtualWorkspace::new();
        let file = ws.def(source);
        let model = ws.analysis.semantic_model(file);
        let calls: Vec<_> = model
            .chunk()
            .unwrap()
            .descendants::<LuaCallExpr>()
            .map(|call| model.type_of_expr(call.get_syntax_id()))
            .collect();
        assert_eq!(calls[0], ws.ty("Child?"), "{calls:?}");
        assert_eq!(calls[1], ws.ty("Parent?"));
        assert_eq!(calls[2], ws.ty("Child?"));
        // Call 3 has incompatible bindings. Call 4 has no declared result.
        assert_eq!(calls[3], LuaType::Unknown);
        let diagnostics = check_source(source);
        let mismatches: Vec<_> = diagnostics
            .iter()
            .filter(|d| {
                matches!(
                    d.code,
                    DiagnosticCode::ParamTypeMismatch | DiagnosticCode::GenericConstraintMismatch
                )
            })
            .map(|d| source[d.range].trim_matches(['(', ')']))
            .collect();
        assert_eq!(
            mismatches,
            ["input", "input", "input", "input", "other", "mixed"],
            "{diagnostics:#?}"
        );
        assert!(
            diagnostics
                .iter()
                .any(|d| &source[d.range] == "other" && d.message.contains("Child")),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn optional_constrained_argument_checks_forwarded_and_array_inputs() {
        let source = r#"
            ---@class Parent
            ---@field name string
            ---@class Child: Parent
            ---@field value integer
            local api = {}
            ---@generic T: Parent
            ---@param obj T
            ---@return T
            function api.copy(obj) return obj end
            ---@generic T: Parent
            ---@param list T[]
            function api.list(list) end
            ---@generic T: Parent
            ---@param list T[]
            ---@param obj T
            ---@return T
            function api.take(list,obj) return obj end
            ---@generic T: Parent
            ---@param x T?
            local function forward(x)
                api.copy(x)
            end
            ---@param input Child?
            ---@param nullable (Child?)[]
            local function run(input, nullable)
                api.list(nullable)
                api.take(nullable, input)
            end
        "#;
        let mut ws = VirtualWorkspace::new();
        let file = ws.def(source);
        let model = ws.analysis.semantic_model(file);
        let calls: Vec<_> = model
            .chunk()
            .unwrap()
            .descendants::<LuaCallExpr>()
            .map(|call| model.type_of_expr(call.get_syntax_id()))
            .collect();
        // Overload matching has no lexical site to recover the forwarded
        // type parameter. The invalid call still gets a diagnostic below.
        assert_eq!(calls[0], LuaType::Unknown);
        assert_eq!(calls[2], ws.ty("Child?"));
        let diagnostics = check_source(source);
        let args: Vec<_> = diagnostics
            .iter()
            .filter(|d| {
                matches!(
                    d.code,
                    DiagnosticCode::ParamTypeMismatch | DiagnosticCode::GenericConstraintMismatch
                )
            })
            .map(|d| &source[d.range])
            .collect();
        assert_eq!(
            args,
            ["x", "nullable", "nullable", "input"],
            "{diagnostics:#?}"
        );
        assert!(
            !diagnostics
                .iter()
                .any(|d| d.message.contains("expected `Child?` but found `Child?`"))
        );
    }

    #[test]
    fn optional_constrained_argument_checks_later_parameters_and_prefers_overloads() {
        let source = r#"
            ---@class Parent
            ---@field name string
            ---@class Derived: Parent
            ---@field value integer
            local api = {}
            ---@generic T: Parent
            ---@param obj T
            ---@param list T[]
            function api.check(obj, list) end

            ---@overload fun(obj: Derived?): string
            ---@generic T: Parent
            ---@param obj T
            ---@return T
            function api.pick(obj) end

            ---@param input Derived?
            ---@param wrong string[]
            ---@param good Derived[]
            local function run(input, wrong, good)
                api.check(input, wrong)
                api.check(input, good)
                return api.pick(input)
            end
        "#;
        let mut ws = VirtualWorkspace::new();
        let file = ws.def(source);
        let model = ws.analysis.semantic_model(file);
        let pick = model
            .chunk()
            .unwrap()
            .descendants::<LuaCallExpr>()
            .find(|call| call.syntax().text() == "api.pick(input)")
            .unwrap();
        assert_eq!(model.type_of_expr(pick.get_syntax_id()), LuaType::String);
        let diagnostics = check_source(source);
        let mismatches: Vec<_> = diagnostics
            .iter()
            .filter(|d| d.code == DiagnosticCode::ParamTypeMismatch)
            .map(|d| &source[d.range])
            .collect();
        assert_eq!(mismatches, ["input", "wrong", "input"], "{diagnostics:#?}");
        assert!(
            diagnostics
                .iter()
                .any(|d| &source[d.range] == "wrong" && d.message.contains("Derived")),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn optional_constrained_argument_keeps_result_and_reports_the_argument() {
        let source = r#"
            ---@class Base
            ---@field name string

            ---@class Child: Base
            ---@field value integer

            local api = {}
            ---@generic T: Base
            ---@param obj T
            ---@return T
            function api.copy(obj) return obj end

            ---@generic T: Base
            ---@param obj T?
            ---@return T?
            function api.optional(obj) return obj end

            ---@param input Child?
            local function test(input)
                api.optional(input)
                local result = api.copy(input)
                if not input then return end
                return api.copy(input), result
            end
        "#;
        let mut ws = VirtualWorkspace::new();
        let file = ws.def(source);
        let model = ws.analysis.semantic_model(file);
        let results: Vec<_> = model
            .chunk()
            .unwrap()
            .descendants::<LuaCallExpr>()
            .filter(|call| call.syntax().text() == "api.copy(input)")
            .map(|call| model.type_of_expr(call.get_syntax_id()))
            .collect();
        assert_eq!(results.len(), 2);
        assert!(!matches!(results[1], LuaType::Unknown | LuaType::Any));
        assert_eq!(results[0], LuaType::make_nullable(results[1].clone()));
        let optional = model
            .chunk()
            .unwrap()
            .descendants::<LuaCallExpr>()
            .find(|call| call.syntax().text() == "api.optional(input)")
            .unwrap();
        assert_eq!(model.type_of_expr(optional.get_syntax_id()), results[0]);
        let diagnostics = check_source(source);
        let mismatches: Vec<_> = diagnostics
            .iter()
            .filter(|d| {
                matches!(
                    d.code,
                    DiagnosticCode::ParamTypeMismatch | DiagnosticCode::GenericConstraintMismatch
                )
            })
            .map(|d| u32::from(d.range.start()) as usize)
            .collect();
        assert_eq!(
            mismatches,
            [source.find("api.copy(input)").unwrap() + "api.copy(".len()],
            "{diagnostics:#?}"
        );
    }

    // 泛型约束取自调用所在函数, 跳过无注释方法并区分不同函数的同名泛型.
    #[test]
    fn test_parameter_constraint_uses_enclosing_signature() {
        let source = r#"
            ---@param value table
            local function consume(value) end

            ---@class Host
            local M = {}
            function M:other() end

            ---@generic T: table
            ---@param obj T | function
            function M:bind(obj)
                if type(obj) == 'table' then
                    consume(obj)
                end
            end

            ---@generic T: string
            ---@param invalid T
            function M:reject(invalid)
                consume(invalid)
            end

            ---@generic T: table
            function M:outer()
                ---@generic T: string
                ---@param invalid T
                local function inner(invalid)
                    consume(invalid)
                end
                return inner
            end
            return M
            "#;
        let diagnostics = check_source(source);
        let mismatches: Vec<_> = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == DiagnosticCode::ParamTypeMismatch)
            .collect();
        assert_eq!(mismatches.len(), 2, "{diagnostics:#?}");
        assert_eq!(
            mismatches
                .iter()
                .map(|diagnostic| u32::from(diagnostic.range.start()) as usize)
                .collect::<Vec<_>>(),
            source
                .match_indices("consume(invalid)")
                .map(|(start, _)| start + "consume(".len())
                .collect::<Vec<_>>(),
            "{mismatches:#?}"
        );
    }

    // 重载参数名后的可选标记应影响参数数量筛选和显式 nil 的类型检查.
    #[test]
    fn test_overload_optional_parameter_marker() {
        for (args, expected) in [
            ("'message'", 0),
            ("'message', nil", 0),
            ("'message', 1", 0),
            ("'message', false", 1),
        ] {
            let diagnostics = check_source(&format!(
                r#"
                local M = {{}}
                ---@overload fun(message: string, level?: integer): string
                ---@param thread thread
                ---@return string
                function M.trace(thread) return '' end
                M.trace({args})
                "#,
            ));
            assert_eq!(
                diagnostics
                    .iter()
                    .filter(|diagnostic| diagnostic.code == DiagnosticCode::ParamTypeMismatch)
                    .count(),
                expected,
                "{args}: {diagnostics:#?}"
            );
        }
    }

    // 显式参数注释优先于字段签名, 未标注的参数仍从字段类型推断.
    #[test]
    fn test_member_callback_explicit_param_overrides_context() {
        for (annotation, expected) in [
            ("---@param value integer", 0),
            ("---@param value string", 1),
            ("", 1),
        ] {
            let diagnostics = check_source(&format!(
                r#"
                ---@class Data
                ---@field callback fun(value: string, count: integer)
                local Data = {{}}

                ---@param number integer
                local function consume(number) return number end
                ---@param data Data
                local function wrap(data)
                    ---@diagnostic disable-next-line: assign-type-mismatch
                    {annotation}
                    data.callback = function(value, count)
                        consume(value)
                        consume(count)
                    end
                end
                return wrap
                "#,
            ));
            assert_eq!(
                diagnostics
                    .iter()
                    .filter(|diagnostic| diagnostic.code == DiagnosticCode::ParamTypeMismatch)
                    .count(),
                expected,
                "{annotation}: {diagnostics:#?}"
            );
        }
    }

    // 联合接收者的同名函数重载仍应完整参与调用检查.
    #[test]
    fn test_union_member_overloads_remain_available() {
        let diagnostics = check_source(
            r#"
            ---@class A
            ---@field run fun(value: string)
            ---@field run fun(value: integer)
            local A = {}
            ---@class B
            ---@field run fun(value: string)
            ---@field run fun(value: integer)
            local B = {}
            ---@param obj A|B
            local function run(obj)
                obj.run('a')
                obj.run(1)
            end
            return A, B, run
            "#,
        );
        assert!(
            diagnostics
                .iter()
                .all(|diagnostic| diagnostic.code != DiagnosticCode::ParamTypeMismatch),
            "{diagnostics:#?}"
        );
    }

    // 联合类型的每个分支都应使用派生类覆盖后的字段, 未覆盖的分支仍保留 nil.
    #[test]
    fn test_union_member_overrides_base_field() {
        for (receiver, expected_mismatches) in [("A|B", 0), ("A|Base", 1)] {
            let mut ws = VirtualWorkspace::new();
            let expected_type = ws.ty("integer|string");
            let file_id = ws.def(&format!(
                r#"
                ---@class Base
                ---@field handle? unknown
                local Base = {{}}
                ---@class A: Base
                ---@field handle integer
                local A = {{}}
                ---@class B: Base
                ---@field handle string
                local B = {{}}

                ---@param handle integer|string
                local function consume(handle) return handle end
                ---@param obj {receiver}
                local function read(obj) return consume(obj.handle) end
                return Base, A, B, read
                "#,
            ));
            let model = ws.analysis.semantic_model(file_id);
            let index = model
                .chunk()
                .expect("chunk")
                .descendants::<LuaIndexExpr>()
                .next()
                .expect("member access");
            let ty = model.type_of_expr(index.get_syntax_id());
            if expected_mismatches == 0 {
                assert_eq!(ty, expected_type);
            } else {
                assert!(ty.is_nullable(), "{ty:?}");
            }
            let diagnostics = ws
                .analysis
                .diagnose_file(file_id, CancellationToken::new())
                .expect("diagnostics");
            let count = diagnostics
                .iter()
                .filter(|diagnostic| {
                    diagnostic.code
                        == Some(NumberOrString::String(
                            DiagnosticCode::ParamTypeMismatch.get_name().to_string(),
                        ))
                })
                .count();
            assert_eq!(count, expected_mismatches, "{receiver}: {diagnostics:#?}");
        }
    }

    // 全局环境是表, 应可用作 load 环境和普通表参数, 但不能用作字符串.
    #[test]
    fn test_global_environment_table_compatibility() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            ---@param env table
            local function accept(env)
                return env
            end
            accept(_G)
            accept(_ENV)
            load('return 1', nil, 't', _G)

            ---@type table
            local globals = _G

            ---@return table
            local function environment()
                return _ENV
            end

            ---@type string
            local invalid = _G
            return globals, environment, invalid
            "#,
        );
        let diagnostics = ws
            .analysis
            .diagnose_file(file_id, CancellationToken::new())
            .expect("diagnostics");
        let codes = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == Some(DiagnosticSeverity::WARNING))
            .map(|diagnostic| diagnostic.code.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            codes,
            vec![Some(NumberOrString::String(
                DiagnosticCode::AssignTypeMismatch.get_name().to_string()
            ))],
            "{diagnostics:#?}"
        );
    }

    // 绑定到模块成员的枚举应接受已声明的值, 并拒绝枚举之外的值.
    #[test]
    fn test_enum_declared_on_member_assignment() {
        for (attribute, valid, invalid) in [("", "1", "2"), ("(key)", "'circle'", "'other'")] {
            let diagnostics = check_source(&format!(
                r#"
                local M = {{}}
                ---@enum{attribute} Shape
                M.shape = {{ circle = 1 }}

                ---@param shape Shape
                local function draw(shape)
                    return shape
                end
                draw({valid})
                draw({invalid})
                return M
                "#,
            ));
            let mismatches = diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == DiagnosticCode::ParamTypeMismatch)
                .collect::<Vec<_>>();
            assert_eq!(mismatches.len(), 1, "{attribute}: {diagnostics:#?}");
        }
    }

    #[test]
    fn test_pcall_preserves_the_declared_callback_type() {
        for callback_type in [
            "fun(x: string|boolean): integer",
            "Callback",
            "(fun(x: string): integer) | (fun(x: boolean): integer)",
            "OverloadedCallback",
        ] {
            let source = format!(
                r#"
                ---@alias Callback fun(x: string|boolean): integer
                ---@alias OverloadedCallback (fun(x: string): integer) | (fun(x: boolean): integer)
                ---@type {callback_type}
                ---@return integer
                local callback = function(x) return x and 1 or 0 end
                callback('ok')
                callback(true)
                pcall(callback, 'ok')
                pcall(callback, true)
                callback(1)
                pcall(callback, 1)
                "#
            );
            let diagnostics = check_source(&source);
            assert_eq!(diagnostics.len(), 2, "{source}\n{diagnostics:#?}");
            for diagnostic in diagnostics {
                assert_eq!(diagnostic.code, DiagnosticCode::ParamTypeMismatch);
                assert_eq!(&source[diagnostic.range], "1");
            }
        }
    }

    #[test]
    fn test_callable_contracts_keep_branch_guards() {
        let source = r#"
            ---@class NumberCallback
            ---@overload fun(value: number)
            local NumberCallback = {}
            ---@type (fun(value: string)) | NumberCallback
            local accept
            if type(accept) == 'function' then
                accept('ok')
                pcall(accept, 'ok')
                accept = (accept)
                accept(42)
                pcall(accept, 42)
            end
            return NumberCallback
        "#;
        let diagnostics = check_source(source);
        assert_eq!(diagnostics.len(), 2, "{diagnostics:#?}");
        for diagnostic in diagnostics {
            assert_eq!(diagnostic.code, DiagnosticCode::ParamTypeMismatch);
            assert_eq!(&source[diagnostic.range], "42");
        }
    }

    #[test]
    fn test_callable_contract_guards_follow_writes_and_branch_joins() {
        for (body, expected) in [
            (
                "if type(accept) == 'function' then accept = replacement; accept(42); pcall(accept, 42) end",
                0,
            ),
            (
                "if type(accept) == 'function' then accept('ok') else accept(42) end\naccept('ok'); pcall(accept, 'ok'); accept(42); pcall(accept, 42)",
                0,
            ),
            (
                "---@cast accept fun(value: boolean)|NumberCallback\nif type(accept) == 'function' then accept = replacement; accept(true); pcall(accept, true); accept('wrong'); pcall(accept, 'wrong') end",
                2,
            ),
        ] {
            let source = format!(
                r#"
                ---@class NumberCallback
                ---@overload fun(value: number)
                local NumberCallback = {{}}
                ---@type (fun(value: string)) | NumberCallback
                local accept
                ---@type NumberCallback
                local replacement
                {body}
                return NumberCallback
                "#
            );
            let diagnostics = check_source(&source)
                .into_iter()
                .filter(|diagnostic| {
                    matches!(
                        diagnostic.code,
                        DiagnosticCode::ParamTypeMismatch | DiagnosticCode::AssignTypeMismatch
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(diagnostics.len(), expected, "{source}\n{diagnostics:#?}");
            for diagnostic in diagnostics {
                assert_eq!(diagnostic.code, DiagnosticCode::ParamTypeMismatch);
                assert_eq!(&source[diagnostic.range], "'wrong'");
            }
        }
    }

    #[test]
    fn test_callable_contracts_include_later_named_casts() {
        for (arguments, expected) in [("'ok', 1", 0), ("'ok', 'wrong'", 2)] {
            let source = format!(
                r#"
                ---@type fun(value: string)
                local accept
                accept('ok')
                ---@cast accept fun(value: string, count: number)
                accept({arguments})
                pcall(accept, {arguments})
                "#
            );
            let diagnostics = check_source(&source);
            assert_eq!(diagnostics.len(), expected, "{source}\n{diagnostics:#?}");
            for diagnostic in diagnostics {
                assert_eq!(diagnostic.code, DiagnosticCode::ParamTypeMismatch);
                assert_eq!(&source[diagnostic.range], "'wrong'");
            }
        }
    }

    #[test]
    fn test_overloads_preserve_nested_function_generics() {
        for (overload, extra_argument) in [
            ("fun()", ""),
            (
                "fun(item: T, values: {[K in 'x']: {[P in 'y']: T}}, mode: boolean)",
                ", true",
            ),
        ] {
            for (value, expected) in [("42", 0), ("'wrong'", 2)] {
                let source = format!(
                    r#"
                    ---@generic T: number
                    ---@param item T
                    ---@param values {{[K in 'x']: {{[P in 'y']: T}}}}
                    ---@overload {overload}
                    local function accept(item, values) return item, values end
                    accept(42, {{x = {{y = {value}}}}}{extra_argument})
                    pcall(accept, 42, {{x = {{y = {value}}}}}{extra_argument})
                    "#
                );
                let diagnostics = check_source(&source);
                assert_eq!(diagnostics.len(), expected, "{source}\n{diagnostics:#?}");
                for diagnostic in diagnostics {
                    assert_eq!(diagnostic.code, DiagnosticCode::ParamTypeMismatch);
                    assert_eq!(&source[diagnostic.range], "{x = {y = 'wrong'}}");
                }
            }
        }
    }

    #[test]
    fn test_replacement_casts_do_not_restore_original_overloads() {
        for returns in ["", ": number"] {
            let source = format!(
                r#"
                ---@param value number
                ---@return number
                ---@overload fun(value: string): string
                local function accept(value) return value end
                ---@type number|string
                local other
                ---@cast other string
                accept('ok')
                pcall(accept, 'ok')
                ---@cast accept fun(value: number){returns}
                accept(42)
                pcall(accept, 42)
                accept('wrong')
                pcall(accept, 'wrong')
                return other
                "#
            );
            let diagnostics = check_source(&source);
            assert_eq!(diagnostics.len(), 2, "{source}\n{diagnostics:#?}");
            for diagnostic in diagnostics {
                assert_eq!(diagnostic.code, DiagnosticCode::ParamTypeMismatch);
                assert_eq!(&source[diagnostic.range], "'wrong'");
            }
        }
    }

    #[test]
    fn test_removal_casts_do_not_restore_removed_overloads() {
        for (cast, expected) in [("-nil", 0), ("-fun(value: string)", 2)] {
            let source = format!(
                r#"
                ---@param value number
                ---@overload fun(value: string)
                ---@overload fun(value: boolean)
                local function accept(value) return value end
                ---@cast accept {cast}
                accept(42)
                pcall(accept, 42)
                accept(true)
                pcall(accept, true)
                accept('text')
                pcall(accept, 'text')
                "#
            );
            let diagnostics = check_source(&source);
            assert_eq!(diagnostics.len(), expected, "{source}\n{diagnostics:#?}");
            for diagnostic in diagnostics {
                assert_eq!(diagnostic.code, DiagnosticCode::ParamTypeMismatch);
                assert_eq!(&source[diagnostic.range], "'text'");
            }
        }
    }

    #[test]
    fn test_typed_globals_keep_contracts_from_each_file() {
        let mut ws = VirtualWorkspace::new();
        for (file, domain) in [("strings.lua", "string"), ("numbers.lua", "number")] {
            ws.def_file(
                file,
                &format!(
                    r#"
                    ---@alias Callback_{domain} fun(value: {domain}): {domain}
                    ---@type Callback_{domain}
                    ---@param value any
                    ---@return any
                    function accept(value) return value end
                    "#
                ),
            );
        }
        for (argument, expected) in [("42", 0), ("'text'", 0), ("false", 2)] {
            let diagnostics = param_type_diagnostics(
                &mut ws,
                &format!("accept({argument})\npcall(accept, {argument})"),
            );
            assert_eq!(diagnostics.len(), expected, "{argument}: {diagnostics:#?}");
        }
    }

    #[test]
    fn test_typed_global_contracts_apply_casts_after_collecting_files() {
        for domains in [["string", "number"], ["number", "string"]] {
            let mut ws = VirtualWorkspace::new();
            for domain in domains {
                ws.def_file(
                    &format!("{domain}.lua"),
                    &format!(
                        "---@type fun(value: {domain})\n---@param value any\nfunction accept(value) return value end"
                    ),
                );
            }
            for (cast, accepted) in [
                ("+fun(value: boolean)", [true, true, true]),
                ("-fun(value: string)", [false, true, false]),
                ("fun(value: boolean)", [false, false, true]),
                ("", [true, true, false]),
            ] {
                for (argument, accepted) in ["'text'", "42", "false"].into_iter().zip(accepted) {
                    let source = format!(
                        "{}\naccept({argument})\npcall(accept, {argument})",
                        if cast.is_empty() {
                            String::new()
                        } else {
                            format!("---@cast accept {cast}")
                        }
                    );
                    let diagnostics = param_type_diagnostics(&mut ws, &source);
                    assert_eq!(
                        diagnostics.len(),
                        if accepted { 0 } else { 2 },
                        "{domains:?}, {source}: {diagnostics:#?}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_typed_global_contracts_keep_function_guards() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "strings.lua",
            "---@type fun(value: string)\naccept = function(value) return value end",
        );
        ws.def_file(
            "numbers.lua",
            r#"
            ---@class NumberCallback
            ---@overload fun(value: number)
            local NumberCallback = {}
            ---@type NumberCallback
            accept = function(value) return value end
            return NumberCallback
        "#,
        );
        let diagnostics = param_type_diagnostics(
            &mut ws,
            r#"
            if type(accept) == 'function' then
                accept('ok')
                pcall(accept, 'ok')
                accept(42)
                pcall(accept, 42)
            else
                accept(42)
                pcall(accept, 42)
                accept('wrong')
                pcall(accept, 'wrong')
            end
            accept('ok')
            accept(42)
            ---@type NumberCallback
            local replacement
            ---@cast accept +fun(value: boolean)
            if type(accept) == 'function' then
                accept = replacement
                accept('ok')
                pcall(accept, 'ok')
                accept(true)
                pcall(accept, true)
                accept(42)
                pcall(accept, 42)
            end
        "#,
        );
        assert_eq!(diagnostics.len(), 4, "{diagnostics:#?}");
    }

    #[test]
    fn test_custom_pcall_checks_its_own_parameters() {
        for (definition, self_assignment) in [
            ("local function pcall", "pcall = pcall"),
            ("function pcall", ""),
        ] {
            for (options, expected) in [("42", 0), ("'wrong'", 1)] {
                let source = format!(
                    r#"
                    ---@alias Callback fun(value: string)
                    ---@param callback Callback
                    local function run(callback)
                        ---@type Callback
                        local target = callback
                        ---@param cb Callback
                        ---@param options integer
                        {definition}(cb, options) return cb, options end
                        {self_assignment}
                        return pcall(target, {options})
                    end
                    return run
                "#
                );
                let diagnostics = check_source(&source);
                assert_eq!(diagnostics.len(), expected, "{source}: {diagnostics:#?}");
                for diagnostic in diagnostics {
                    assert_eq!(diagnostic.code, DiagnosticCode::ParamTypeMismatch);
                    assert_eq!(&source[diagnostic.range], "'wrong'");
                }
            }
        }
    }

    #[test]
    fn test_local_pcall_alias_keeps_builtin_forwarding() {
        for alias in [
            "",
            "local pcall = pcall",
            "local original = pcall; local pcall = original",
            "local pcall = (pcall)",
            "local pcall = pcall; pcall = pcall",
            "local original = pcall; local pcall; pcall = original",
        ] {
            for (callback, valid, invalid) in [
                (
                    "---@type fun(fields: {value: number})\nlocal accept",
                    "{value = 42}",
                    "{value = 'wrong'}",
                ),
                (
                    "---@param value number\nlocal function accept(value) return value end",
                    "42",
                    "'wrong'",
                ),
            ] {
                for (argument, accepted) in [(valid, true), (invalid, false)] {
                    let source = format!("{alias}\n{callback}\npcall(accept, {argument})");
                    let mut ws = VirtualWorkspace::new_with_init_std_lib();
                    let file_id = ws.def(&source);
                    let diagnostics = ws
                        .analysis
                        .diagnose_file(file_id, CancellationToken::new())
                        .unwrap();
                    assert_eq!(
                        diagnostics.is_empty(),
                        accepted,
                        "{source}: {diagnostics:#?}"
                    );
                    for diagnostic in diagnostics {
                        assert!(matches!(
                            diagnostic.code,
                            Some(NumberOrString::String(code))
                                if code == DiagnosticCode::AssignTypeMismatch.get_name()
                                    || code == DiagnosticCode::ParamTypeMismatch.get_name()
                        ));
                        // Report the bad argument, not a mismatch on the callback itself.
                        assert!(diagnostic.range.start.character >= "pcall(accept, ".len() as u32);
                    }
                }
            }
        }
    }

    #[test]
    fn test_pcall_alias_writes_keep_builtin_forwarding() {
        for (setup, before, after) in [
            (
                "local pcall = pcall",
                "for _ = 1, 2 do",
                "end\npcall = pcall",
            ),
            (
                "local pcall = pcall",
                "local function run()",
                "end\npcall = (pcall)\nreturn run",
            ),
            ("pcall = pcall", "", ""),
            (
                "local original = pcall; local pcall = original",
                "for _ = 1, 2 do",
                "end\npcall = original",
            ),
            (
                "local original = pcall; local pcall; pcall = original",
                "for _ = 1, 2 do\npcall = original",
                "end",
            ),
            (
                "local original = pcall; local pcall = original",
                "local function run()",
                "end\npcall = original\nreturn run",
            ),
            ("local original = pcall; pcall = original", "", ""),
            (
                "local pcall = pcall",
                "for _ = 1, 2 do\nlocal previous = pcall; pcall = previous",
                "end",
            ),
        ] {
            for (value, accepted) in [("42", true), ("'wrong'", false)] {
                let source = format!(
                    "{setup}\n---@type fun(fields: {{value: number}})\nlocal accept\n{before}\npcall(accept, {{value = {value}}})\n{after}"
                );
                let mut ws = VirtualWorkspace::new_with_init_std_lib();
                let file_id = ws.def(&source);
                let diagnostics = ws
                    .analysis
                    .diagnose_file(file_id, CancellationToken::new())
                    .unwrap();
                assert_eq!(
                    diagnostics.is_empty(),
                    accepted,
                    "{source}: {diagnostics:#?}"
                );
                for diagnostic in diagnostics {
                    assert!(matches!(
                        diagnostic.code,
                        Some(NumberOrString::String(code))
                            if code == DiagnosticCode::AssignTypeMismatch.get_name()
                                || code == DiagnosticCode::ParamTypeMismatch.get_name()
                    ));
                    assert_eq!(
                        diagnostic.range.start.character,
                        "pcall(accept, ".len() as u32
                    );
                }
            }
        }
    }

    #[test]
    fn test_pcall_alias_writes_keep_replacement_parameters() {
        for (before, after) in [
            ("for _ = 1, 2 do", "end"),
            ("local function run()", "end\nreturn run"),
        ] {
            for (value, expected) in [("42", 0), ("'wrong'", 1)] {
                let source = format!(
                    "---@type function\nlocal pcall = pcall\n---@type fun(fields: {{value: number}})\nlocal accept\n---@param callback fun(fields: {{value: number}})\n---@param options integer\nlocal function replacement(callback, options) return callback, options end\npcall = replacement\n{before}\npcall(accept, {value})\n{after}"
                );
                let mut ws = VirtualWorkspace::new_with_init_std_lib();
                let file_id = ws.def(&source);
                let diagnostics = ws
                    .analysis
                    .diagnose_file(file_id, CancellationToken::new())
                    .unwrap();
                assert_eq!(diagnostics.len(), expected, "{source}: {diagnostics:#?}");
                for diagnostic in diagnostics {
                    assert_eq!(
                        diagnostic.code,
                        Some(NumberOrString::String(
                            DiagnosticCode::ParamTypeMismatch.get_name().to_string()
                        ))
                    );
                    assert_eq!(
                        diagnostic.range.start.character,
                        "pcall(accept, ".len() as u32
                    );
                }
            }
        }
    }

    #[test]
    fn test_global_pcall_self_assignment_keeps_cross_file_replacements() {
        let custom = "---@param callback fun(fields: {value: number})\n---@param options integer\nfunction pcall(callback, options) return callback, options end";
        for custom_first in [true, false] {
            for (value, expected) in [("42", 0), ("'wrong'", 1)] {
                let mut ws = VirtualWorkspace::new_with_init_std_lib();
                if custom_first {
                    ws.def_file("custom.lua", custom);
                }
                let source = format!(
                    "pcall = pcall\n---@type fun(fields: {{value: number}})\nlocal accept\npcall(accept, {value})"
                );
                let file_id = ws.def_file("calls.lua", &source);
                if !custom_first {
                    ws.def_file("custom.lua", custom);
                }
                let diagnostics = ws
                    .analysis
                    .diagnose_file(file_id, CancellationToken::new())
                    .unwrap();
                assert_eq!(diagnostics.len(), expected, "{source}: {diagnostics:#?}");
                for diagnostic in diagnostics {
                    assert_eq!(
                        diagnostic.code,
                        Some(NumberOrString::String(
                            DiagnosticCode::ParamTypeMismatch.get_name().to_string()
                        ))
                    );
                    assert_eq!(
                        diagnostic.range.start.character,
                        "pcall(accept, ".len() as u32
                    );
                }
            }
        }
    }

    #[test]
    #[ignore = "Known bug before ef507415: overload contracts and candidate selection"]
    fn test_overloaded_function_values_keep_each_supported_contract() {
        for (setup, value) in [
            ("", "identity"),
            ("local alias = identity", "alias"),
            ("local mod = {identity = identity}", "mod.identity"),
        ] {
            for (domain, argument, valid) in [
                ("number", "1", true),
                ("string", "'text'", true),
                ("boolean", "true", false),
            ] {
                for (context, code) in [
                    (
                        format!(
                            "---@type fun(value: {domain}): {domain}\nlocal handler = {value}\nreturn handler"
                        ),
                        DiagnosticCode::AssignTypeMismatch,
                    ),
                    (
                        format!(
                            "---@param callback fun(value: {domain}): {domain}\nlocal function use(callback) return callback({argument}) end\nreturn use({value})"
                        ),
                        DiagnosticCode::ParamTypeMismatch,
                    ),
                    (
                        format!(
                            "---@return fun(value: {domain}): {domain}\nlocal function factory() return {value} end\nreturn factory"
                        ),
                        DiagnosticCode::ReturnTypeMismatch,
                    ),
                    (
                        format!(
                            "---@param ... fun(value: {domain}): {domain}\nlocal function use(...) return ... end\nreturn use({value})"
                        ),
                        DiagnosticCode::ParamTypeMismatch,
                    ),
                ] {
                    let diagnostics = check_source(&format!(
                        "---@param value number\n---@return number\n---@overload fun(value: string): string\nlocal function identity(value) return value end\n{setup}\n{context}"
                    ));
                    let expected = if valid { vec![] } else { vec![code] };
                    assert_eq!(
                        diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
                        expected,
                        "{domain}, {context}: {diagnostics:?}"
                    );
                }
            }
        }
    }

    #[test]
    #[ignore = "Known bug before ef507415: overload contracts and candidate selection"]
    fn test_generic_wrappers_preserve_overloads_and_callback_results() {
        let source = r#"
            ---@param value number
            ---@return number
            ---@overload fun(value: string): string
            local function identity(value) return value end
            ---@generic T
            ---@param value T
            ---@return T
            local function preserve(value) return value end
            local alias = preserve(identity)
            ---@generic R
            ---@param callback fun(value: string): R
            ---@return R
            local function apply(callback) return callback('text') end
            local result = apply(alias)
            ---@type string
            local correct = result
            ---@type number
            local wrong = result
            return correct, wrong
        "#;
        let diagnostics = check_source(source);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert_eq!(diagnostics[0].code, DiagnosticCode::AssignTypeMismatch);
        assert_eq!(
            usize::from(diagnostics[0].range.start()),
            source.rfind("result").unwrap()
        );
    }

    #[test]
    #[ignore = "Known bug before ef507415: overload contracts and candidate selection"]
    fn test_generic_callbacks_prefer_specific_overloads_to_broad_fallbacks() {
        for (params, fallback, definition) in [
            (
                "---@param value number",
                "any",
                "local function identity(value) return value end",
            ),
            (
                "---@param value number",
                "unknown",
                "local function identity(value) return value end",
            ),
            (
                "---@param value any",
                "any",
                "local function identity(value) return value end",
            ),
            (
                "---@param value number\n---@param extra? number",
                "any",
                "local function identity(value, extra) return extra or value end",
            ),
            (
                "---@param ... number",
                "any",
                "local function identity(...) return ... end",
            ),
        ] {
            for (setup, callback) in [
                ("", "identity"),
                ("local alias = identity", "alias"),
                ("local mod = {identity = identity}", "mod.identity"),
            ] {
                let source = format!(
                    r#"
                {params}
                ---@return {fallback}
                ---@overload fun(value: number): number
                {definition}
                {setup}
                ---@generic R
                ---@param callback fun(value: number): R
                ---@return R
                local function apply(callback) return callback(1) end
                local result = apply({callback})
                ---@type number
                local correct = result
                ---@type string
                local wrong = result
                return correct, wrong
                "#
                );
                let diagnostics = check_source(&source);
                assert_eq!(diagnostics.len(), 1, "{callback}: {diagnostics:?}");
                assert_eq!(diagnostics[0].code, DiagnosticCode::AssignTypeMismatch);
                assert_eq!(
                    usize::from(diagnostics[0].range.start()),
                    source.rfind("result").unwrap()
                );
            }
        }
    }

    #[test]
    #[ignore = "Known bug before ef507415: overload contracts and candidate selection"]
    fn test_callback_overloads_cannot_require_arguments_the_caller_omits() {
        for overload in [
            "fun(value: number, first: string): string",
            "fun(value: number, ...: [string, string]...): string",
        ] {
            for (setup, callback) in [
                ("", "choose"),
                ("local alias = choose", "alias"),
                ("local mod = {choose = choose}", "mod.choose"),
            ] {
                let source = format!(
                    r#"
                    ---@param value number
                    ---@param first? number
                    ---@param second? number
                    ---@return number
                    ---@overload {overload}
                    local function choose(value, first, second)
                        return first or second or value
                    end
                    {setup}
                    ---@generic R
                    ---@param callback fun(value: number): R
                    ---@return R
                    local function apply(callback) return callback(1) end
                    local result = apply({callback})
                    ---@type number
                    local correct = result
                    ---@type string
                    local wrong = result
                    return correct, wrong
                    "#
                );
                let diagnostics = check_source(&source);
                assert_eq!(
                    diagnostics.len(),
                    1,
                    "{overload}, {callback}: {diagnostics:?}"
                );
                assert_eq!(diagnostics[0].code, DiagnosticCode::AssignTypeMismatch);
                assert_eq!(
                    usize::from(diagnostics[0].range.start()),
                    source.rfind("result").unwrap()
                );
            }
        }
    }

    #[test]
    #[ignore = "Known bug before ef507415: overload contracts and candidate selection"]
    fn test_replacing_an_overloaded_function_requires_every_contract() {
        for (replacement, valid) in [
            (
                "---@param value number\n---@return number\nlocal function replacement(value) return value end",
                false,
            ),
            (
                "---@param value string\n---@return string\n---@overload fun(value: number): number\nlocal function replacement(value) return value end",
                true,
            ),
        ] {
            let diagnostics = check_source(&format!(
                "---@param value number\n---@return number\n---@overload fun(value: string): string\nlocal function identity(value) return value end\n{replacement}\nidentity = replacement\nreturn identity"
            ));
            let expected = if valid {
                vec![]
            } else {
                vec![DiagnosticCode::AssignTypeMismatch]
            };
            assert_eq!(
                diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
                expected,
                "{replacement}: {diagnostics:?}"
            );
        }
    }

    #[test]
    fn test_function_union_must_match_for_every_possible_value() {
        let diagnostics = check_source(
            r#"
            ---@param value number
            ---@return number
            local function numeric(value) return value end
            ---@param value string
            ---@return string
            local function text(value) return value end
            ---@param callback fun(value: number): number
            local function use(callback) return callback(1) end
            ---@param choose boolean
            local function run(choose)
                local callback = choose and numeric or text
                return use(callback)
            end
            return run
            "#,
        );
        assert_eq!(
            diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
            vec![DiagnosticCode::ParamTypeMismatch],
            "{diagnostics:?}"
        );
    }

    #[test]
    #[ignore = "Known bug before ef507415: overload contracts and candidate selection"]
    fn test_overload_count_and_types_must_match_one_candidate() {
        for definition in [
            "local function accept(first, second) return first, second end",
            "local accept = function(first, second) return first, second end",
        ] {
            for callee in ["accept", "(accept)", "alias", "mod.accept"] {
                for protected in [false, true] {
                    for (arguments, valid) in
                        [("1, 2", true), ("'a', 'b', 'c'", true), ("42, 1, 2", false)]
                    {
                        let call = if protected {
                            format!("pcall({callee}, {arguments})")
                        } else {
                            format!("{callee}({arguments})")
                        };
                        let mut ws = VirtualWorkspace::new_with_init_std_lib();
                        let file_id = ws.def(&format!(
                            "---@param first number\n---@param second number\n---@overload fun(...: string)\n{definition}\nlocal alias = accept\nlocal mod = {{accept = accept}}\n{call}\nreturn alias, mod"
                        ));
                        let model = ws.analysis.semantic_model(file_id);
                        let diagnostics =
                            check::check_file(&model, Arc::new(CheckConfig::new(&ws.get_emmyrc())));
                        assert_eq!(
                            diagnostics.is_empty(),
                            valid,
                            "{definition}, {call}: {diagnostics:?}"
                        );
                        assert!(
                            diagnostics
                                .iter()
                                .all(|d| d.code == DiagnosticCode::ParamTypeMismatch),
                            "{call}: {diagnostics:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn test_reassigned_function_does_not_keep_previous_overloads() {
        let diagnostics = check_source(
            r#"
            ---@param first number
            ---@param second number
            ---@overload fun(...: string)
            local accept = function(first, second) return first, second end
            ---@param value boolean
            accept = function(value) return value end
            accept('text')
            "#,
        );
        assert_eq!(
            diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
            vec![
                DiagnosticCode::ParamTypeMismatch,
                DiagnosticCode::AssignTypeMismatch
            ],
            "{diagnostics:?}"
        );
    }

    #[test]
    fn test_dictionary_overload_requires_matching_keys_values_and_mode() {
        for (call, valid) in [
            ("accept({'a'}, 'a')", true),
            ("accept({count = 1}, 1)", true),
            ("accept({count = 1}, 'a')", false),
            ("accept({'a'}, 1)", false),
            ("accept({[key] = 1}, 1)", true),
            ("accept({[key] = 1}, 'a')", false),
            ("accept({count = nil}, 'a')", true),
            ("accept({count = nil}, 1)", true),
        ] {
            let protected_call = call.replacen("accept(", "pcall(accept, ", 1);
            let diagnostics = check_source(&format!(
                r#"
                local key = 'count'
                ---@param values table<integer, string>
                ---@param mode string
                ---@overload fun(values: table<string, integer>, mode: integer)
                local function accept(values, mode) return values, mode end
                {call}
                {protected_call}
                return key
                "#,
            ));
            assert_eq!(
                diagnostics.len(),
                if valid { 0 } else { 2 },
                "{call}: {diagnostics:?}"
            );
            assert!(
                diagnostics
                    .iter()
                    .all(|d| d.code == DiagnosticCode::ParamTypeMismatch),
                "{call}: {diagnostics:?}"
            );
        }
    }

    #[test]
    #[ignore = "Known bug before ef507415: dictionary key and value validation"]
    fn test_dictionary_arguments_use_actual_computed_key_types() {
        for (key, domain, valid) in [
            ("1", "integer", true),
            ("1", "string", false),
            ("'entry'", "string", true),
            ("'entry'", "integer", false),
        ] {
            let diagnostics = check_source(&format!(
                "local key = {key}\n---@param values table<{domain}, string>\nlocal function accept(values) return values end\naccept({{[key] = 'ok'}})"
            ));
            assert_eq!(
                diagnostics.is_empty(),
                valid,
                "{domain}, {key}: {diagnostics:?}"
            );
            assert!(
                diagnostics
                    .iter()
                    .all(|d| d.code == DiagnosticCode::ParamTypeMismatch),
                "{diagnostics:?}"
            );
        }
    }

    #[test]
    fn test_dictionary_arguments_check_the_final_value_of_repeated_keys() {
        for (constructor, valid) in [
            ("{entry = 42, [key] = 'ok'}", true),
            ("{[key] = 42, entry = 'ok'}", true),
            ("{entry = 'ok', [key] = 42}", false),
            ("{entry = 42, [key] = nil}", true),
        ] {
            let diagnostics = check_source(&format!(
                "local key = 'entry'\n---@param values table<string, string>\nlocal function accept(values) return values end\naccept({constructor})\npcall(accept, {constructor})\nreturn key"
            ));
            assert_eq!(
                diagnostics.len(),
                if valid { 0 } else { 2 },
                "{constructor}: {diagnostics:?}"
            );
            assert!(
                diagnostics
                    .iter()
                    .all(|d| d.code == DiagnosticCode::ParamTypeMismatch),
                "{diagnostics:?}"
            );
        }
    }

    #[test]
    fn test_dictionary_arguments_allow_absent_nullable_entries() {
        for (value_type, expected) in [("integer|nil", 0), ("string|nil", 2)] {
            let source = format!(
                r#"
                ---@param values table<string, integer>
                local function accept(values) return values end
                ---@param value {value_type}
                local function use(value)
                    accept({{entry = value}})
                    pcall(accept, {{entry = value}})
                end
                return use
                "#
            );
            let diagnostics = check_source(&source);
            assert_eq!(diagnostics.len(), expected, "{source}\n{diagnostics:#?}");
            assert!(
                diagnostics
                    .iter()
                    .all(|d| d.code == DiagnosticCode::ParamTypeMismatch),
                "{diagnostics:#?}"
            );
        }
    }

    #[test]
    fn test_dictionary_arguments_check_the_completed_stable_interface() {
        let diagnostics = check_source(
            "---@param values table<string, string>\nlocal function accept(values) return values end\nlocal values = {}\naccept(values)\nvalues.count = 1\nreturn values",
        );
        assert_eq!(
            diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
            [DiagnosticCode::ParamTypeMismatch],
            "{diagnostics:?}"
        );
    }

    #[test]
    #[ignore = "Known bug before ef507415: static object fields lose precedence over index signatures"]
    fn test_table_fields_use_static_members_before_index_signatures() {
        for target in ["{[1]: number, [integer]: string}", "Record"] {
            for key in ["1", "1.0", "key"] {
                for (value, valid) in [("42", true), ("'text'", false)] {
                    for use_value in [
                        format!("---@type {target}\nlocal value = {{[{key}] = {value}}}"),
                        format!("accept({{[{key}] = {value}}})"),
                    ] {
                        let mut ws = VirtualWorkspace::new();
                        assert_eq!(
                            ws.has_no_diagnostic(
                                DiagnosticCode::AssignTypeMismatch,
                                &format!(
                                    r#"
                                    ---@class Record
                                    ---@field [1] number
                                    ---@field [integer] string
                                    local Record = {{}}
                                    local key = 1
                                    ---@type fun(value: {target})
                                    local accept
                                    {use_value}
                                    "#,
                                ),
                            ),
                            valid,
                            "{target}, {use_value}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn test_table_argument_fields_follow_call_generic_bindings() {
        for (generic, call, valid) in [
            ("T", "accept(1, {value = 2})", true),
            ("T", "accept('hello', {value = 'world'})", true),
            ("const T", "accept(1, {value = 1})", true),
            ("const T", "accept(1, {value = 2})", false),
            ("T", "accept--[[@<number>]](1, {value = 2})", true),
            ("T", "accept--[[@<number>]](1, {value = 'text'})", false),
        ] {
            for fields in ["{value: T}", "Fields<T>", "{[string]: T}"] {
                let diagnostics = check_source(&format!(
                    r#"
                    ---@alias Fields<T> {{value: T}}
                    ---@generic {generic}
                    ---@param item T
                    ---@param values {fields}
                    local function accept(item, values) return item, values end
                    {call}
                    "#,
                ));
                assert_eq!(
                    diagnostics.is_empty(),
                    valid,
                    "{fields}, {generic}, {call}: {diagnostics:?}"
                );
                if !valid {
                    assert!(
                        diagnostics.iter().any(|d| matches!(
                            d.code,
                            DiagnosticCode::ParamTypeMismatch | DiagnosticCode::AssignTypeMismatch
                        )),
                        "{diagnostics:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_table_argument_fields_use_method_parameter_positions() {
        for (call, valid) in [
            ("mod:accept({value = 2})", true),
            ("mod.accept(mod, {value = 2})", true),
            ("mod:accept({value = 'text'})", false),
            ("mod.accept(mod, {value = 'text'})", false),
        ] {
            let diagnostics = check_source(&format!(
                r#"
                ---@class Module
                ---@field value string
                local mod = {{value = 'text'}}
                ---@generic T
                ---@param receiver T
                ---@param fields {{value: number}}
                function mod.accept(receiver, fields) return receiver, fields end
                {call}
                "#,
            ));
            assert_eq!(diagnostics.is_empty(), valid, "{call}: {diagnostics:?}");
            if !valid {
                assert!(diagnostics.iter().any(|d| matches!(
                    d.code,
                    DiagnosticCode::ParamTypeMismatch | DiagnosticCode::AssignTypeMismatch
                )));
            }
        }
    }

    #[test]
    fn test_table_argument_fields_accept_any_matching_overload() {
        for (generic_fields, number_fields) in [
            ("{value: T}", "{value: number}"),
            ("{[string]: T}", "{[string]: number}"),
        ] {
            for (call, valid) in [
                ("accept('hello', {value = 2})", true),
                ("accept('hello', {value = 'world'})", true),
                ("accept('hello', {value = false})", false),
            ] {
                let diagnostics = check_source(&format!(
                    r#"
                    ---@type fun<T>(seed: T, fields: {generic_fields}) | fun(seed: string, fields: {number_fields})
                    local accept
                    {call}
                    "#,
                ));
                assert_eq!(
                    diagnostics.is_empty(),
                    valid,
                    "{generic_fields}, {call}: {diagnostics:?}"
                );
                if !valid {
                    assert!(diagnostics.iter().any(|d| matches!(
                        d.code,
                        DiagnosticCode::ParamTypeMismatch | DiagnosticCode::AssignTypeMismatch
                    )));
                }
            }
        }
    }

    #[test]
    fn test_table_argument_fields_use_count_matching_overloads() {
        for (signature, good, bad) in [
            (
                "fun() | fun(fields: {value: number})",
                "accept({value = 2})",
                "accept({value = 'text'})",
            ),
            (
                "fun(seed: number) | fun(seed: number, fields: {[string]: number})",
                "accept(1, {value = 2})",
                "accept(1, {value = 'text'})",
            ),
        ] {
            for (call, valid) in [(good, true), (bad, false)] {
                let diagnostics =
                    check_source(&format!("---@type {signature}\nlocal accept\n{call}"));
                assert_eq!(
                    diagnostics.is_empty(),
                    valid,
                    "{signature}, {call}: {diagnostics:?}"
                );
                if !valid {
                    assert!(diagnostics.iter().any(|d| matches!(
                        d.code,
                        DiagnosticCode::ParamTypeMismatch | DiagnosticCode::AssignTypeMismatch
                    )));
                }
            }
        }
    }

    #[test]
    fn test_table_argument_fields_keep_fixed_arguments_with_varargs() {
        for (signature, call) in [
            (
                "fun() | fun(fields: {value: number}, ...: any)",
                "accept({value = VALUE}, ...)",
            ),
            (
                "fun() | fun(fields: {[string]: number}, ...: any)",
                "accept({value = VALUE}, ...)",
            ),
            (
                "fun(seed: any) | fun(seed: any, fields: {value: number})",
                "accept(..., {value = VALUE})",
            ),
            (
                "fun(fields: {value: string}) | fun(fields: {value: number}, tail: any)",
                "accept({value = VALUE}, (...))",
            ),
        ] {
            for (value, valid) in [("2", true), ("'text'", false)] {
                let call = call.replace("VALUE", value);
                let diagnostics = check_source(&format!(
                    r#"
                    ---@type {signature}
                    local accept
                    local function forward(...)
                        {call}
                    end
                    return forward
                    "#,
                ));
                assert_eq!(
                    diagnostics.is_empty(),
                    valid,
                    "{signature}, {call}: {diagnostics:?}"
                );
                if !valid {
                    assert!(diagnostics.iter().any(|d| matches!(
                        d.code,
                        DiagnosticCode::ParamTypeMismatch | DiagnosticCode::AssignTypeMismatch
                    )));
                }
            }
        }
    }

    #[test]
    fn test_forwarded_varargs_preserve_possible_argument_counts() {
        for (annotation, call, valid) in [
            ("", "accept(...)", true),
            ("", "accept({value = 'text'}, ...)", true),
            (
                "---@param ... [boolean]...",
                "accept({value = 2}, ...)",
                true,
            ),
            (
                "---@param ... [boolean]...",
                "accept({value = 'text'}, ...)",
                false,
            ),
        ] {
            let diagnostics = check_source(&format!(
                r#"
                ---@type fun() | fun(fields: {{value: string}}) | fun(fields: {{value: number}}, tail: boolean)
                local accept
                {annotation}
                local function forward(...)
                    {call}
                end
                return forward
                "#,
            ));
            assert_eq!(
                diagnostics.is_empty(),
                valid,
                "{annotation}, {call}: {diagnostics:?}"
            );
            if !valid {
                assert!(diagnostics.iter().any(|d| matches!(
                    d.code,
                    DiagnosticCode::ParamTypeMismatch | DiagnosticCode::AssignTypeMismatch
                )));
            }
        }
    }

    #[test]
    fn test_protected_calls_use_count_matching_overloads() {
        for (fields, valid) in [("{value = 2}", true), ("{value = 'text'}", false)] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            assert_eq!(
                ws.has_no_diagnostic(
                    DiagnosticCode::ParamTypeMismatch,
                    &format!(
                        r#"
                        ---@type fun() | fun(fields: {{[string]: number}})
                        local accept
                        pcall(accept, {fields})
                        "#,
                    ),
                ),
                valid,
                "{fields}"
            );
        }
    }

    #[test]
    fn test_protected_calls_keep_fixed_arguments_with_varargs() {
        for (fields, valid) in [("{value = 2}", true), ("{value = 'text'}", false)] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            assert_eq!(
                ws.has_no_diagnostic(
                    DiagnosticCode::ParamTypeMismatch,
                    &format!(
                        r#"
                        ---@type fun() | fun(fields: {{[string]: number}}, ...: any)
                        local accept
                        local function forward(...)
                            pcall(accept, {fields}, ...)
                        end
                        return forward
                        "#,
                    ),
                ),
                valid,
                "{fields}"
            );
        }
    }

    #[test]
    #[ignore = "Known bug before ef507415: table union members are not checked as complete alternatives"]
    fn test_table_union_arguments_accept_each_matching_member() {
        for callee in ["accept(", "pcall(accept, "] {
            for fields in [
                "{value: number}|{value: string}",
                "{[string]: number}|{[string]: string}",
                "Fields",
            ] {
                for (value, valid) in [("2", true), ("'text'", true), ("false", false)] {
                    let mut ws = VirtualWorkspace::new_with_init_std_lib();
                    let file_id = ws.def(&format!(
                        r#"
                        ---@alias Fields {{value: number}}|{{value: string}}
                        ---@type fun(fields: {fields})
                        local accept
                        {callee}{{value = {value}}})
                        "#,
                    ));
                    let diagnostics = ws
                        .analysis
                        .diagnose_file(file_id, CancellationToken::new())
                        .unwrap();
                    assert_eq!(
                        diagnostics.is_empty(),
                        valid,
                        "{callee}, {fields}, {value}: {diagnostics:?}"
                    );
                    if !valid {
                        assert!(diagnostics.iter().any(|d| matches!(
                            &d.code,
                            Some(NumberOrString::String(code))
                                if code == DiagnosticCode::AssignTypeMismatch.get_name()
                        )));
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "Known bug before ef507415: callable class generic and optional parameters"]
    fn test_callable_classes_keep_generic_and_optional_parameters() {
        for (call, valid) in [
            ("factory()", true),
            ("factory(1)", true),
            ("factory('text')", false),
            ("pcall(factory)", true),
            ("pcall(factory, 1)", true),
            ("pcall(factory, 'text')", false),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            let file = ws.def(&format!(
                r#"
                ---@class Factory<T>
                ---@overload fun(value?: T): T
                ---@type Factory<number>
                local factory
                {call}
                "#,
            ));
            let diagnostics = ws
                .analysis
                .diagnose_file(file, CancellationToken::new())
                .unwrap();
            assert_eq!(diagnostics.is_empty(), valid, "{call}: {diagnostics:?}");
            if !valid {
                assert!(diagnostics.iter().any(|diagnostic| matches!(
                    &diagnostic.code,
                    Some(NumberOrString::String(code))
                        if code == DiagnosticCode::ParamTypeMismatch.get_name()
                )));
            }
        }
    }

    #[test]
    fn test_table_unions_use_assignment_rules_for_each_member() {
        for allow_base in [true, false] {
            for fields in ["Options", "Options|nil", "Options|{state: 'off'}"] {
                for callee in ["accept(", "pcall(accept, "] {
                    let mut ws = VirtualWorkspace::new_with_init_std_lib();
                    let mut config = ws.analysis.get_emmyrc().deref().clone();
                    config.strict.doc_base_const_match_base_type = allow_base;
                    ws.analysis.update_config(Arc::new(config));
                    let file = ws.def(&format!(
                        r#"
                        ---@alias Options {{state: 'on'}}
                        ---@type fun(options: {fields})
                        local accept
                        ---@param state string
                        local function forward(state)
                            {callee}{{state = state}})
                        end
                        return forward
                        "#,
                    ));
                    let diagnostics = ws
                        .analysis
                        .diagnose_file(file, CancellationToken::new())
                        .unwrap();
                    assert_eq!(
                        diagnostics.is_empty(),
                        allow_base,
                        "{allow_base}, {fields}, {callee}: {diagnostics:?}"
                    );
                }
            }
        }
    }

    #[test]
    #[ignore = "Known bug before ef507415: table union members are not checked as complete alternatives"]
    fn test_table_union_arguments_require_one_complete_member() {
        for (fields, value, valid) in [
            ("{left: number}|{right: string}", "{left = 2}", true),
            ("{left: number}|{right: string}", "{right = 'text'}", true),
            ("{left: number}|{right: string}", "{left = false}", false),
            (
                "{a: number, b: number}|{a: string, b: string}",
                "{a = 2, b = 'text'}",
                false,
            ),
            ("table|{value: number}", "{value = 'text'}", true),
            ("{value: number}|nil", "{value = 'text'}", false),
            ("{value: number}|fun()", "{value = 'text'}", false),
            (
                "{nested: {left: number}}|{nested: {right: string}}",
                "{nested = {right = 'text'}}",
                true,
            ),
            (
                "{nested: {left: number}}|{nested: {right: string}}",
                "{nested = {left = false}}",
                false,
            ),
        ] {
            for callee in ["accept(", "pcall(accept, "] {
                let mut ws = VirtualWorkspace::new_with_init_std_lib();
                let file_id = ws.def(&format!(
                    "---@type fun(fields: {fields})\nlocal accept\n{callee}{value})",
                ));
                let diagnostics = ws
                    .analysis
                    .diagnose_file(file_id, CancellationToken::new())
                    .unwrap();
                assert_eq!(
                    diagnostics.is_empty(),
                    valid,
                    "{callee}, {fields}, {value}: {diagnostics:?}"
                );
            }
        }
    }

    #[test]
    #[ignore = "Known bug before ef507415: pcall aliases do not share forwarding checks"]
    fn test_pcall_aliases_keep_callback_field_checks() {
        for (alias, callee) in [
            ("local pcall = pcall", "pcall"),
            ("local protected = pcall", "protected"),
            (
                "local protected = (pcall); local pcall = protected",
                "pcall",
            ),
            ("", "(pcall)"),
        ] {
            for (value, valid) in [("2", true), ("'text'", false)] {
                let mut ws = VirtualWorkspace::new_with_init_std_lib();
                let file_id = ws.def(&format!(
                    r#"
                    {alias}
                    ---@type fun(fields: {{value: number}})
                    local accept
                    {callee}(accept, {{value = {value}}})
                    "#,
                ));
                let diagnostics = ws
                    .analysis
                    .diagnose_file(file_id, CancellationToken::new())
                    .unwrap();
                assert_eq!(
                    diagnostics.is_empty(),
                    valid,
                    "{alias}, {callee}, {value}: {diagnostics:?}"
                );
                if !valid {
                    assert!(diagnostics.iter().any(|d| matches!(
                        &d.code,
                        Some(NumberOrString::String(code))
                            if code == DiagnosticCode::AssignTypeMismatch.get_name()
                    )));
                }
            }
        }
    }

    #[test]
    #[ignore = "Known bug before ef507415: pcall aliases do not share forwarding checks"]
    fn test_pcall_aliases_use_the_value_at_each_read() {
        for (alias, callee, later) in [
            ("local pcall = pcall", "pcall", "pcall = wrap"),
            ("local pcall; pcall = original_pcall", "pcall", ""),
            ("local pcall = pcall; pcall = pcall", "pcall", ""),
            ("local pcall = pcall", "pcall", "pcall = pcall"),
            (
                "local source = pcall; local protected = source; source = wrap",
                "protected",
                "",
            ),
            (
                "local protected; if flag then protected = pcall else protected = original_pcall end",
                "protected",
                "",
            ),
        ] {
            for (value, valid) in [("2", true), ("'text'", false)] {
                let mut ws = VirtualWorkspace::new_with_init_std_lib();
                let file_id = ws.def(&format!(
                    r#"
                    local original_pcall = pcall
                    local function wrap(callback, ...)
                        return original_pcall(callback, ...)
                    end
                    ---@type boolean
                    local flag
                    {alias}
                    ---@type fun(fields: {{value: number}})
                    local accept
                    {callee}(accept, {{value = {value}}})
                    {later}
                    return wrap, flag, {callee}
                    "#,
                ));
                let diagnostics = ws
                    .analysis
                    .diagnose_file(file_id, CancellationToken::new())
                    .unwrap();
                assert_eq!(
                    diagnostics.is_empty(),
                    valid,
                    "{alias}, {later}, {value}: {diagnostics:?}"
                );
                if !valid {
                    assert!(diagnostics.iter().any(|d| matches!(
                        &d.code,
                        Some(NumberOrString::String(code))
                            if code == DiagnosticCode::AssignTypeMismatch.get_name()
                    )));
                }
            }
        }
    }

    #[test]
    #[ignore = "Known bug before ef507415: function replacement keeps stale builtin identity"]
    fn test_function_definition_replaces_builtin_parameters() {
        for (value, valid) in [("'text'", true), ("42", false)] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            let file_id = ws.def(&format!(
                r#"
                local protected = pcall
                ---@type fun(fields: {{value: number}})
                local accept
                protected(accept, {{value = 2}})
                ---@param value string
                function protected(callback, value) return callback, value end
                protected(accept, {value})
                "#,
            ));
            let diagnostics = ws
                .analysis
                .diagnose_file(file_id, CancellationToken::new())
                .unwrap();
            assert_eq!(diagnostics.is_empty(), valid, "{value}: {diagnostics:?}");
            if !valid {
                assert!(diagnostics.iter().any(|d| matches!(
                    &d.code,
                    Some(NumberOrString::String(code))
                        if code == DiagnosticCode::ParamTypeMismatch.get_name()
                )));
            }
        }
    }

    #[test]
    fn test_replaced_pcall_uses_its_new_parameters() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            local pcall = pcall
            ---@type fun(fields: {value: number})
            local accept
            pcall(accept, {value = 2})
            pcall = function(callback, value) return callback, value end
            pcall(accept, {value = 'text'})
            "#,
        );
        let diagnostics = ws
            .analysis
            .diagnose_file(file_id, CancellationToken::new())
            .unwrap();
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
    }

    #[test]
    #[ignore = "Known bug before ef507415: tuple parameter tails do not check every argument"]
    fn test_variadic_tuple_tails_check_each_argument() {
        for callee in ["accept(", "pcall(accept, "] {
            for (values, valid) in [
                ("42, 'a', 'b'", true),
                ("42, 'a', false", false),
                ("42, 'a', 'b', false", false),
            ] {
                let mut ws = VirtualWorkspace::new_with_init_std_lib();
                assert_eq!(
                    ws.has_no_diagnostic(
                        DiagnosticCode::ParamTypeMismatch,
                        &format!(
                            r#"
                            ---@param ... [number, string...]...
                            local function accept(...) return ... end
                            {callee}{values})
                            "#,
                        ),
                    ),
                    valid,
                    "{callee}{values})"
                );
            }
        }
    }

    #[test]
    #[ignore = "Known bug before ef507415: indexed mapped keys do not fully evaluate"]
    fn test_mapped_parameter_evaluates_indexed_keys() {
        for (keys, good, bad) in [
            ("({keys: 'x'})['keys']", "{x = 'text'}", "{x = 42}"),
            ("Source['keys']", "{x = 'text'}", "{x = 42}"),
            ("Keys", "{x = 'text'}", "{x = 42}"),
            (
                "({keys: 'x' | 'y'})['keys']",
                "{x = 'text', y = 'text'}",
                "{x = 42, y = 'text'}",
            ),
        ] {
            for (value, valid) in [(good, true), (bad, false)] {
                let diagnostics = check_source(&format!(
                    r#"
                    ---@class Source: {{keys: 'x'}}
                    local Source = {{}}
                    ---@alias Keys Source['keys']

                    ---@param fields {{[K in {keys}]: string}}
                    local function accept(fields) return fields end
                    accept({value})
                    return Source
                    "#,
                ));
                assert_eq!(
                    diagnostics.is_empty(),
                    valid,
                    "{keys}, {value}: {diagnostics:?}"
                );
                if !valid {
                    assert!(diagnostics.iter().any(|d| matches!(
                        d.code,
                        DiagnosticCode::ParamTypeMismatch | DiagnosticCode::AssignTypeMismatch
                    )));
                }
            }
        }
    }

    #[test]
    fn test_table_argument_fields_check_each_variadic_argument() {
        for (call, valid) in [
            ("accept(42, {x = 1}, {y = 2})", true),
            ("accept(42, {x = 1}, {y = 'text'})", false),
        ] {
            let diagnostics = check_source(&format!(
                r#"
                ---@generic T
                ---@param seed T
                ---@param ... {{[string]: T}}
                local function accept(seed, ...) return seed, ... end
                {call}
                "#,
            ));
            assert_eq!(diagnostics.is_empty(), valid, "{call}: {diagnostics:?}");
            if !valid {
                assert!(diagnostics.iter().any(|d| matches!(
                    d.code,
                    DiagnosticCode::ParamTypeMismatch | DiagnosticCode::AssignTypeMismatch
                )));
            }
        }
    }

    #[test]
    fn test_table_argument_fields_use_parameter_diagnostic_settings() {
        for (disabled, expected) in [
            (
                DiagnosticCode::AssignTypeMismatch,
                vec![DiagnosticCode::ParamTypeMismatch],
            ),
            (DiagnosticCode::ParamTypeMismatch, vec![]),
        ] {
            let mut emmyrc = Emmyrc::default();
            emmyrc.diagnostics.disable.push(disabled);
            let diagnostics = check_source_with_emmyrc(
                r#"
                ---@generic T
                ---@param seed T
                ---@param fields {[string]: T}
                local function accept(seed, fields) return seed, fields end
                accept(42, {value = 'text'})
                "#,
                emmyrc,
            );
            assert_eq!(
                diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
                expected,
                "{disabled:?}: {diagnostics:?}"
            );
        }
    }

    #[test]
    fn test_mapped_parameter_keeps_function_generic_values() {
        for (mapped, value, valid) in [
            ("{[K in 'x']: T}", "{x = 42}", true),
            ("{[K in 'x']: T}", "{x = 'x'}", false),
            ("{[K in 'x']: {[P in 'y']: T}}", "{x = {y = 42}}", true),
            ("{[K in 'x']: {[P in 'y']: T}}", "{x = {y = 'x'}}", false),
            ("{[T in 'x']: T}", "{x = 'x'}", true),
            ("{[T in 'x']: T}", "{x = 42}", false),
            (
                "{[K in 'x']: (string extends infer K and K or never)}",
                "{x = 'text'}",
                true,
            ),
            (
                "{[K in 'x']: (string extends infer K and K or never)}",
                "{x = 42}",
                false,
            ),
        ] {
            let diagnostics = check_source(&format!(
                r#"
                ---@generic T: number
                ---@param item T
                ---@param values {mapped}
                local function accept(item, values) return item, values end
                accept(42, {value})
                "#,
            ));
            assert_eq!(
                diagnostics.is_empty(),
                valid,
                "{mapped}, {value}: {diagnostics:?}"
            );
            if !valid {
                assert!(
                    diagnostics.iter().any(|d| matches!(
                        d.code,
                        DiagnosticCode::ParamTypeMismatch | DiagnosticCode::AssignTypeMismatch
                    )),
                    "{diagnostics:?}"
                );
            }
        }
    }

    #[test]
    fn test_table_overloads_use_the_same_candidates_through_pcall() {
        for (valid, invalid) in [
            ("accept({count = 1}, true)", "accept({count = 1})"),
            (
                "pcall(accept, {count = 1}, true)",
                "pcall(accept, {count = 1})",
            ),
        ] {
            let source = format!(
                r#"
                ---@param entries table<integer, string>
                ---@overload fun(entries: table<string, integer>, required: boolean)
                local function accept(entries) return entries end
                {valid}
                {invalid}
                "#
            );
            let diagnostics = check_source(&source);
            assert_eq!(diagnostics.len(), 1, "{source}\n{diagnostics:#?}");
            assert_eq!(diagnostics[0].code, DiagnosticCode::ParamTypeMismatch);
            assert_eq!(
                usize::from(diagnostics[0].range.start()),
                source.rfind("{count = 1}").unwrap(),
                "{source}\n{diagnostics:#?}"
            );
        }
    }

    #[test]
    fn test_table_constructor_record_literals_use_the_same_rules() {
        for (declaration, valid, invalid) in [
            (
                "---@param value {mode: 'read'}",
                "{mode = 'read'}",
                "{mode = 'write'}",
            ),
            (
                "---@class Options\n---@field mode 'read'\n\n---@param value Options",
                "{mode = 'read'}",
                "{mode = 'write'}",
            ),
            (
                "---@alias Options {mode: 'read'}\n\n---@param value table<integer, Options>",
                "{{mode = 'read'}}",
                "{{mode = 'write'}}",
            ),
        ] {
            let source = format!(
                "{declaration}\nlocal function accept(value) return value end\naccept({valid})\naccept({invalid})"
            );
            let diagnostics = check_source(&source);
            assert_eq!(diagnostics.len(), 1, "{source}\n{diagnostics:#?}");
            assert_eq!(diagnostics[0].code, DiagnosticCode::ParamTypeMismatch);
            assert_eq!(&source[diagnostics[0].range], invalid);
        }
    }

    #[test]
    fn test_function_argument_accepts_any_parameter() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            ---@param value any
            local function accept(value) print(value) end
            ---@param f function
            local function use(f) accept(f) end
            use(function() end)
            "#,
        );
        let diagnostics = ws
            .analysis
            .diagnose_file(file_id, CancellationToken::new())
            .unwrap();
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn test_function_argument_accepts_unknown_parameter() {
        for target in ["unknown", "any", "function", "unknown|string"] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            assert!(
                ws.has_no_diagnostic(
                    DiagnosticCode::ParamTypeMismatch,
                    &format!(
                        r#"
                    ---@param value {target}
                    local function accept(value) return value end
                    ---@param callback function
                    local function run(callback) return accept(callback) end
                "#
                    ),
                ),
                "target: {target}"
            );
        }
    }

    #[test]
    fn test_guarded_function_argument_accepts_unannotated_helper() {
        for expression in [
            "accept(value)",
            "type(value) == 'function' and accept(value) or value",
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            assert!(
                ws.has_no_diagnostic(
                    DiagnosticCode::ParamTypeMismatch,
                    &format!(
                        r#"
                    local function accept(value) return value end
                    ---@param value unknown
                    local function run(value)
                        if type(value) == 'function' then
                            return {expression}
                        end
                    end
                "#
                    ),
                ),
                "expression: {expression}"
            );
        }
    }

    #[test]
    fn test_function_argument_to_unknown_keeps_scalar_rejections() {
        for target in ["string", "number"] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            assert!(
                !ws.has_no_diagnostic(
                    DiagnosticCode::ParamTypeMismatch,
                    &format!(
                        r#"
                    ---@param value {target}
                    local function accept(value) return value end
                    ---@param callback function
                    local function run(callback) return accept(callback) end
                "#
                    ),
                ),
                "target: {target}"
            );
        }
    }

    #[test]
    fn test_function_argument_preserves_narrow_parameter_checks() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            ---@param value number
            local function accept_number(value) print(value) end
            ---@param callback fun(value: string): string
            local function accept_callback(callback) print(callback('hello')) end
            ---@param f function
            ---@param callback fun(value: number): number
            local function use(f, callback)
                accept_number(f)
                accept_callback(callback)
            end
            use(function() end, function(value) return value end)
            "#,
        );
        let diagnostics = ws
            .analysis
            .diagnose_file(file_id, CancellationToken::new())
            .unwrap();
        let codes: Vec<_> = diagnostics
            .iter()
            .map(|diagnostic| diagnostic.code.clone())
            .collect();
        assert_eq!(
            codes,
            vec![Some(NumberOrString::String("param-type-mismatch".into())); 2],
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn test_tuple_argument_accepts_valid_elements() {
        for (target, value) in [
            ("[integer, integer]", "{1, 2}"),
            ("[integer, integer]?", "{1, 2}"),
            ("Pair", "{1, 2}"),
            ("Pair?", "{1, 2}"),
            ("Pair?", "nil"),
            ("[integer, integer?]", "{1}"),
            ("[integer, integer?]", "{1, 2}"),
            ("[integer, integer|string]", "{1, \"text\"}"),
            ("Pair", "{1, 2, 3}"),
        ] {
            let diagnostics = check_source(&format!(
                r#"
                ---@alias Pair [integer, integer]
                ---@param pair {target}
                local function use_pair(pair) return pair end
                use_pair({value})
                "#,
            ));
            assert!(diagnostics.is_empty(), "{target}, {value}: {diagnostics:?}");
        }
    }

    #[test]
    fn test_tuple_argument_rejects_invalid_elements() {
        for (target, value) in [
            ("[integer, integer]", "{1, \"bad\"}"),
            ("[integer, integer]?", "{1, \"bad\"}"),
            ("Pair", "{1, \"bad\"}"),
            ("Pair?", "{1, \"bad\"}"),
            ("[integer, integer?]", "{1, \"bad\"}"),
            ("[integer, integer|boolean]", "{1, \"bad\"}"),
            ("Pair", "{1}"),
            ("Pair | [string, string] | boolean", "{1, \"bad\"}"),
        ] {
            let diagnostics = check_source(&format!(
                r#"
                ---@alias Pair [integer, integer]
                ---@param pair {target}
                local function use_pair(pair) return pair end
                use_pair({value})
                "#,
            ));
            assert_eq!(
                diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
                vec![DiagnosticCode::ParamTypeMismatch],
                "{target}, {value}: {diagnostics:?}"
            );
        }
    }

    fn param_type_diagnostics(ws: &mut VirtualWorkspace, block_str: &str) -> Vec<Diagnostic> {
        ws.analysis
            .diagnostic
            .enable_only(DiagnosticCode::ParamTypeMismatch);
        let file_id = ws.def(block_str);
        let code = Some(NumberOrString::String(
            DiagnosticCode::ParamTypeMismatch.get_name().to_string(),
        ));
        ws.analysis
            .diagnose_file(file_id, CancellationToken::new())
            .unwrap_or_default()
            .into_iter()
            .filter(|diagnostic| diagnostic.code == code)
            .collect()
    }

    #[test]
    fn test_any_unknown_accept_any_target() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@param x number
            local function f(x) end

            ---@type any
            local a
            f(a)

            ---@type unknown
            local b
            f(b)
            "#
        ));
    }

    #[test]
    fn test_lambda_callback_no_mismatch() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@param callback fun(msg: string): boolean
                local function f(callback)
                end

                f(function(msg)
                    return true
                end)
            "#
        ));
    }

    #[test]
    fn test_param_type_mismatch_still_runs_when_count_diagnostics_disabled() {
        let mut ws = VirtualWorkspace::new();
        let diagnostics = param_type_diagnostics(
            &mut ws,
            r#"
                ---@param a string
                ---@param b string
                local function test(a, b)
                end

                test(1)
        "#,
        );

        assert_eq!(diagnostics.len(), 1);
        assert!(
            diagnostics[0].message.contains("string"),
            "{}",
            diagnostics[0].message
        );
    }

    #[test]
    fn test_issue_216() {
        let mut ws = VirtualWorkspace::new();

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@alias F1 fun(x: integer):integer
            do
                ---@type F1
                local test = function(x) return x + 1 end

                test("wrong type")
            end
        "#
        ));
    }

    #[test]
    fn test_issue_82() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@generic F: function
            ---@param _a F|integer
            ---@param _b? F
            ---@return F
            function foo(_a, _b)
                return _a
            end
            foo(function() end)
        "#
        ));
    }

    #[test]
    fn test_overload_param_type_mismatch_unions_failed_position() {
        let mut ws = VirtualWorkspace::new();
        let diagnostics = param_type_diagnostics(
            &mut ws,
            r#"
            ---@type fun(name: "游戏-初始化") | fun(name: "游戏-开始")
            local event
            local bad ---@type boolean

            event(bad)
        "#,
        );

        assert_eq!(diagnostics.len(), 1);
        let message = &diagnostics[0].message;
        assert!(message.contains("boolean"), "{message}");
        assert!(message.contains("游戏-初始化"), "{message}");
        assert!(message.contains("游戏-开始"), "{message}");
    }

    #[test]
    fn test_protected_call_sync_callback_with_vararg_alias() {
        for declaration in [
            "---@alias OnTimer fun(timer: Timer, ...)",
            r#"
            ---@alias TimerCallback fun(timer: Timer, ...)
            ---@alias OnTimer TimerCallback
            "#,
            r#"
            ---@alias Callback<T> fun(value: T, ...)
            ---@alias OnTimer Callback<Timer>
            "#,
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            let diagnostics = param_type_diagnostics(
                &mut ws,
                &format!(
                    r#"
                    ---@class Timer
                    {declaration}
                    ---@type OnTimer
                    local on_timer
                    ---@type Timer
                    local timer
                    local protected = pcall
                    xpcall(on_timer)
                    pcall(on_timer, timer, 1, 'text')
                    protected(on_timer, timer, 1, 'text')
                    xpcall(on_timer, tostring, timer, 1, 'text')
                    "#
                ),
            );

            assert!(diagnostics.is_empty(), "{declaration}: {diagnostics:?}");
        }
    }

    #[test]
    fn test_protected_call_sync_callback_checks_vararg_tail() {
        for call in [
            "xpcall(on_timer, tostring, timer, 1, 'wrong')",
            "protected(on_timer, timer, 1, 'wrong')",
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            let diagnostics = param_type_diagnostics(
                &mut ws,
                &format!(
                    r#"
                    ---@class Timer
                    ---@alias OnTimer fun(timer: Timer, ...: number)
                    ---@type OnTimer
                    local on_timer
                    ---@type Timer
                    local timer
                    local protected = pcall
                    pcall(on_timer, timer, 1, 2, 3)
                    protected(on_timer, timer, 1, 2, 3)
                    xpcall(on_timer, tostring, timer, 1, 2, 3)
                    {call}
                    "#
                ),
            );

            assert_eq!(diagnostics.len(), 1, "{call}: {diagnostics:?}");
            assert!(diagnostics[0].message.contains("number"), "{diagnostics:?}");
            assert!(diagnostics[0].message.contains("wrong"), "{diagnostics:?}");
        }
    }

    #[test]
    fn test_issue_75() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            local a, b = pcall(string.rep, "a", "w")
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            local a, b = pcall(string.rep, "a", 10000)
        "#
        ));
    }

    #[test]
    fn test_issue_85() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
        ---@param a table | nil
        local function foo(a)
            a = a or {}
            _ = a.b
        end

        ---@param a table?
        local function _bar(a)
            a = a or {}
            _ = a.b
        end
        "#
        ));
    }

    #[test]
    fn test_issue_84() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
        ---@param _a string[]
        local function bar(_a) end

        ---@param a? string[]?
        local function _foo(a)
            if not a then
                a = {}
            end

            bar(a)

            if not a then
                a = {}
            end

            bar(a)
        end
        "#
        ));
    }

    #[test]
    fn test_issue_83() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
        ---@param _t table<any, string>
        local function foo(_t) end

        foo({})
        foo({'a'})
        foo({'a', 'b'})

        local a ---@type string[]
        foo(a)
        "#
        ));
    }

    #[test]
    fn test_issue_113() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@enum Baz
            local asd = {
                Foo = 0,
                Bar = 1,
                Baz = 2,
            }

            ---@param bob {a: Baz}
            function Foo(bob)
                return Bar(bob)
            end

            ---@param bob {a: Baz}
            function Bar(bob)
            end
        "#
        ));
    }

    #[test]
    fn test_issue_111() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
        local Table = {}

        ---@param target table
        ---@param ... table
        ---@return table
        function Table.mergeInto(target, ...)
            -- Stuff
        end

        ---@param ... table
        ---@return table
        function Table.merge(...)
            return Table.mergeInto({}, ...)
        end
        "#
        ));
    }

    #[test]
    fn test_var_param_check() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
        ---@param target table
        ---@param ... table
        ---@return table
        function mergeInto(target, ...)
            -- Stuff
        end
        "#,
        );

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
        mergeInto({}, 1)
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
        mergeInto({}, {}, {})
        "#
        ));
    }

    #[test]
    fn test_issue_102() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
        ---@param _kind '' | 'Nr' | 'Ln' | 'Cul'
        function foo(_kind) end

        for _, kind in ipairs({ '', 'Nr', 'Ln', 'Cul' }) do
            foo(kind)
        end
        "#
        ));
    }

    #[test]
    fn test_issue_95() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
        local range ---@type { [1]: integer, [2]: integer }

        table.sort(range)
        "#
        ));
    }

    #[test]
    fn test_issue_135() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
        ---@alias A
        ---| "number" # A number

        ---@param a A
        local function f(a)
        end

        f("number")
        "#
        ));
    }

    #[test]
    fn test_colon_call_and_not_colon_define() {
        let mut ws = VirtualWorkspace::new();

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@class Test
            local Test = {}

            ---@param a string
            function Test.name(a)
            end

            Test:name()
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@class Test
            local Test = {}

            ---@param ... any
            function Test.dots(...)
            end

            Test:dots("a", "b", "c")
        "#
        ));
    }

    #[test]
    fn test_issue_148() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            local a = (''):format()
        "#
        ));
    }

    #[test]
    fn test_generic_dots_param() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            local d = select(1, 1, 2, 3)
        "#
        ));
    }

    #[test]
    fn test_bool_as_type() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
        --- @param _x string|true
        function foo(_x) end

        foo(true)
        "#
        ));
    }

    #[test]
    fn test_function() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@param sorter function
            ---@return string[]
            local function getTableKeys(sorter)
                local keys = {}
                table.sort(keys, sorter)
                return keys
            end
        "#
        ));
    }

    #[test]
    fn test_table_array() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@generic K, V
                ---@param t table<K, V>
                ---@return table<V, K>
                local function revertMap(t)
                end

                ---@param arr any[]
                local function sortCallbackOfIndex(arr)
                    ---@type table<any, integer>
                    local indexMap = revertMap(arr)
                end
        "#
        ));
    }

    #[test]
    fn test_table_class() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@param t table
                local function bar(t)
                end

                ---@class D11.A

                ---@type D11.A|any
                local a

                bar(a)
        "#
        ));
    }

    #[test]
    fn test_table_1() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@param t table[]
                local function bar(t)
                end

                ---@type table|any
                local a

                bar(a)
        "#
        ));
    }

    #[test]
    fn test_pairs() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@diagnostic disable: missing-return
                ---@generic K, V
                ---@param t table<K, V> | V[] | {[K]: V}
                ---@return fun(tbl: any):K, std.NotNull<V>
                local function _pairs(t) end

                ---@class D10.A

                ---@type {[string]: D10.A, _id: D10.A}
                local a

                for k, v in _pairs(a) do
                end
        "#
        ));
    }

    #[test]
    fn test_issue_278() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
        local a --- @type type|'callable'
        error(a)  -- expected `string` but found `(type|"callable")`
        "#
        ))
    }

    #[test]
    fn test_issue_696() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
        local ty --- @type type|fun(x:any): boolean

        --- @param _ty fun(v:any):boolean
        local function validate(_ty) end

        if type(ty) == 'function' then
          validate(ty)
        end
        "#
        ));
    }

    #[test]
    fn test_4() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@class D13.Meta
            ---@field __defineGet fun(self: self, key: string, f: fun(self: self): any)

            ---@class D13.Impl: D13.Meta
            local impl = {}

            impl:__defineGet("value", function(self)
                return 1
            end)

            "#
        ));
    }

    #[test]
    fn test_issue_286() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                local a --- @type boolean
                local b --- @type integer?
                local c = a and b or nil
                -- type of c is (nil|true), should be (integer|nil)
                local d = a and b
                -- type of d is (boolean|nil), should be (false|integer|nil)

                ---@param p integer?
                local function f1(p)
                end
                f1(c)

                ---@param p false|integer|nil
                local function f2(p)
                end
                f2(d)
        "#
        ));
    }

    #[test]
    fn test_issue_287() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@param a table
                local function f(a)
                end

                ---@type table?
                local a
                a = a or {}

                f(a)
        "#
        ));
    }

    #[test]
    fn test_issue_336() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            --- @param b string
            --- @param c? boolean
            --- @param d? string
            --- @overload fun(b: string, d: string)
            function foo(b, c, d) end

            foo('number', true)
        "#
        ));
    }

    #[test]
    fn test_issue_348() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                local a --- @type type|'a'
                string.len(a)
        "#
        ));
    }

    #[test]
    fn test_super() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@class py.ETypeMeta

                ---@class py.Vector3: py.ETypeMeta
                ---@class py.FVector3: py.ETypeMeta

                ---@alias Point.HandleType py.FVector3

                ---@class py.Point: py.Vector3

                ---@param point py.Point
                local function test(point)
                end

                ---@type Point.HandleType
                local handle

                test(handle)
        "#
        ));
    }

    #[test]
    fn test_union_type() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@class py.Area
            ---@class py.RecArea: py.Area
            ---@class py.CirArea: py.Area

            ---@param a py.Area
            local function test(a)
            end

            ---@type py.RecArea | py.CirArea
            local a

            test(a)
        "#
        ));
    }

    #[test]
    fn test_super_1() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@class py.SlotType: integer

                ---@param a py.SlotType
                local function test(a)
                end

                ---@type 0|1
                local a

                test(a)
        "#
        ));
    }

    #[test]
    fn test_alias_union_enum() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@alias EventType
                ---| GlobalEventType
                ---| UIEventType

                ---@enum UIEventType
                local UIEventType = {
                    ['UI_CREATE'] = "ET_UI_PREFAB_CREATE_EVENT",
                    ['UI_DELETE'] = "ET_UI_PREFAB_DEL_EVENT",
                }

                ---@enum GlobalEventType
                local GlobalEventType = {
                    ['GAME_INIT'] = "ET_GAME_INIT",
                    ['GAME_PAUSE'] = "ET_GAME_PAUSE",
                }

                ---@param event_name string
                local function get_py_event_name(event_name)
                end

                ---@param a EventType
                local function test(a)
                    get_py_event_name(a)
                end

        "#
        ));
    }

    #[test]
    fn test_alias_union_enum_2() {
        let mut ws = VirtualWorkspace::new();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@alias EventType
                ---| GlobalEventType
                ---| UIEventType

                ---@enum UIEventType
                local UIEventType = {
                    ['UI_CREATE'] = "ET_UI_PREFAB_CREATE_EVENT",
                    ['UI_DELETE'] = "ET_UI_PREFAB_DEL_EVENT",
                }

                ---@enum GlobalEventType
                local GlobalEventType = {
                    ['GAME_INIT'] = 1,
                    ['GAME_PAUSE'] = "ET_GAME_PAUSE",
                }

                ---@param event_name string
                local function get_py_event_name(event_name)
                end

                ---@param a EventType
                local function test(a)
                    get_py_event_name(a)
                end

        "#
        ));
    }

    #[test]
    fn test_empty_class() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@class D4.A: table<integer, string>

                ---@param lua_conf D4.A
                local function enable_global_lua_trigger(lua_conf) end

                ---@return { on_event: fun(trigger: table,  actor, data), [integer]: string }
                function new_global_trigger() end

                local a = new_global_trigger()

                enable_global_lua_trigger(a)
        "#
        ));
    }

    #[test]
    fn test_super_and_enum_1() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@enum AbilityType
                local AbilityType = {
                    HIDE   = 0,
                    NORMAL = 1,
                    COMMON = 2,
                    HERO   = 3,
                }
                ---@class py.AbilityType: integer

                ---@param ability_type py.AbilityType
                local function a(ability_type) end

                ---@param type AbilityType
                local function get(type)
                    local py_list = a(type)
                end
        "#
        ));
    }

    #[test]
    fn test_super_and_enum_2() {
        let mut ws = VirtualWorkspace::new();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@enum AbilityType
                local AbilityType = {
                    HIDE   = "a",
                    NORMAL = 1,
                    COMMON = 2,
                    HERO   = 3,
                }
                ---@class py.AbilityType: integer

                ---@param ability_type py.AbilityType
                local function a(ability_type) end

                ---@param type AbilityType
                local function get(type)
                    local py_list = a(type)
                end
        "#
        ));
    }

    #[test]
    fn test_generic_array() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@class LocalTimer

            ---@generic V
            ---@param list V[]
            ---@return integer
            local function sort(list) end

            ---@type { need_sort: true?, [integer]: LocalTimer }
            local queue = {}
            sort(queue)
        "#
        ));
    }

    #[test]
    fn test_function_union() {
        let mut ws = VirtualWorkspace::new();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@class (partial) D21.A
                local M

                ---@alias EventType
                ---| GlobalEventType
                ---| UIEventType

                ---@enum UIEventType
                local UIEventType = {
                    ['UI_CREATE'] = "ET_UI_PREFAB_CREATE_EVENT",
                }
                ---@enum GlobalEventType
                local GlobalEventType = {
                    ['GAME_INIT'] = "ET_GAME_INIT",
                }

                ---@param event_type EventType
                function M:event(event_type)
                end

                ---@class (partial) D21.A
                ---@field event fun(self: self, event: "游戏-初始化")
                ---@field event fun(self: self, event: "游戏-开始")

                ---@param p boolean
                local function test(p)
                    M:event(p)
                end
        "#
        ));
    }

    #[test]
    fn test_function_union_2() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@class (partial) D21.A
                local M

                ---@alias EventType
                ---| GlobalEventType
                ---| UIEventType

                ---@enum UIEventType
                local UIEventType = {
                    ['UI_CREATE'] = "ET_UI_PREFAB_CREATE_EVENT",
                }
                ---@enum GlobalEventType
                local GlobalEventType = {
                    ['GAME_INIT'] = "ET_GAME_INIT",
                }

                ---@param event_type EventType
                function M:event(event_type)
                end

                ---@class (partial) D21.A
                ---@field event fun(self: self, event: "游戏-初始化")

                ---@param p EventType
                local function test(p)
                    M:event(p)
                end
        "#
        ));
    }

    #[test]
    fn test_function_union_meta() {
        let mut ws = VirtualWorkspace::new();
        let mut emmyrc = ws.analysis.emmyrc.as_ref().clone();
        emmyrc.strict.meta_override_file_define = false;
        ws.analysis.update_config(Arc::new(emmyrc));

        ws.def(
            r#"
                ---@meta
                ---@class (partial) D21.A
                ---@field event fun(self: self, event: "游戏-初始化")
            "#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@class (partial) D21.A
                local M

                ---@alias EventType
                ---| GlobalEventType
                ---| UIEventType

                ---@enum UIEventType
                local UIEventType = {
                    ['UI_CREATE'] = "ET_UI_PREFAB_CREATE_EVENT",
                }
                ---@enum GlobalEventType
                local GlobalEventType = {
                    ['GAME_INIT'] = "ET_GAME_INIT",
                }

                ---@param event_type EventType
                function M:event(event_type)
                end

                ---@param p EventType
                local function test(p)
                    M:event(p)
                end
        "#
        ));
    }

    #[test]
    fn test_function_self() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@class A

                ---@param init fun(self: self)
                local function test(init)
                end

                ---@param superInit fun(self: A)
                local function declare(superInit)
                    test(superInit)
                end
        "#
        ));
    }

    #[test]
    fn test_self_1() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "1.lua",
            r#"
                ---@class D31.A
                local A = {}

                ---@param ... any
                ---@return any, any, any, any
                function A:execute(...)
                end

                return A
            "#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            local A = require("1")

            ---@class D31.B
            local B = {}

            function B:__init()
                self.originalExecute = A.execute
                A.execute = function(trg, ...)
                    self.originalExecute(trg, ...)
                end
            end
        "#
        ));
    }

    #[test]
    fn test_recursive_variadic_inference_preserves_other_diagnostics() {
        let source = r#"
            ---@param ... boolean
            local function recurse(...)
                if ... then return 1, 'done' end
                return 1, recurse(true)
            end
            local result = recurse(false)
            ---@type string
            local wrong = 42
            return result, wrong
        "#;
        let diagnostics = check_source(source);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
        assert_eq!(diagnostics[0].code, DiagnosticCode::AssignTypeMismatch);
        assert_eq!(
            usize::from(diagnostics[0].range.start()),
            source.find("wrong = 42").unwrap() + "wrong = ".len()
        );
    }

    #[test]
    fn test_generic_callback_keeps_prefixed_variadic_results() {
        let source = r#"
            ---@generic First, Rest
            ---@param callback fun(): First, Rest...
            ---@return First, Rest...
            local function wrap(callback) return callback() end
            ---@param ... integer
            local function values(...) return true, ... end
            local packed = {wrap(function() return values(1, 2, 3) end)}
            ---@type boolean
            local first = packed[1]
            ---@type integer
            local valid = packed[3]
            ---@type string?
            local wrong = packed[3]
            return first, valid, wrong
        "#;
        let diagnostics = check_source(source);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
        assert_eq!(diagnostics[0].code, DiagnosticCode::AssignTypeMismatch);
        assert_eq!(
            usize::from(diagnostics[0].range.start()),
            source.rfind("packed[3]").unwrap()
        );
    }

    #[test]
    fn test_long_argument_expression_keeps_type_checks() {
        let expression = vec!["1"; 1500].join(" + ");
        let wrong_number = format!("text_value({expression})");
        let wrong_string = "number_value(1 --[[@as string]])";
        let source = format!(
            r#"
            ---@param value number
            local function number_value(value) return value end
            ---@param value string
            local function text_value(value) return value end
            local unrelated = 1 --[[@as integer]]
            number_value(unrelated)
            number_value({expression})
            {wrong_number}
            text_value(1 --[[@as string]])
            {wrong_string}
        "#
        );
        let diagnostics = check_source(&source);
        assert_eq!(diagnostics.len(), 2, "{diagnostics:#?}");
        let actual: Vec<_> = diagnostics
            .iter()
            .map(|d| (d.code, usize::from(d.range.start())))
            .collect();
        assert_eq!(
            actual,
            vec![
                (
                    DiagnosticCode::ParamTypeMismatch,
                    source.find(&wrong_number).unwrap() + "text_value(".len(),
                ),
                (
                    DiagnosticCode::ParamTypeMismatch,
                    source.find(wrong_string).unwrap() + "number_value(".len(),
                ),
            ]
        );
    }

    #[test]
    fn test_guarded_member_tracks_each_access_and_owner_assignment() {
        let source = r#"
            ---@class A
            ---@field type 'point'
            ---@field handle string?
            ---@class B
            ---@field type 'unit'
            ---@field handle integer?
            ---@param text string
            local function consume(text) return text end
            ---@param target A | B
            ---@param other A
            local function check(target, other)
                if target.handle then
                    if target.type == 'point' then
                        consume(target.handle)
                        consume(other.handle)
                        target.handle = nil
                        consume(target.handle)
                    end
                    target = other
                    if target.type == 'point' then
                        consume(target.handle)
                    end
                end
            end
            return check
        "#;
        let diagnostics = check_source(source);
        let mut actual = diagnostics
            .iter()
            .filter(|d| d.code == DiagnosticCode::ParamTypeMismatch)
            .map(|d| usize::from(d.range.start()))
            .collect::<Vec<_>>();
        actual.sort_unstable();
        let expected = [
            "consume(other.handle)",
            "consume(target.handle)\n                    end",
            "consume(target.handle)\n                    end\n                end",
        ]
        .map(|text| source.find(text).unwrap() + "consume(".len());
        assert_eq!(actual, expected, "{diagnostics:#?}");
    }

    #[test]
    fn test_flow_alias() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let mut emmyrc = ws.analysis.get_emmyrc().deref().clone();
        emmyrc.strict.array_index = false;
        ws.analysis.update_config(Arc::new(emmyrc));

        // With no arguments, callback stays nil; event(callback) must warn.
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@class Trigger
                ---@alias Trigger.CallBack fun(trg: Trigger, ...): any, any, any, any

                ---@param callback Trigger.CallBack
                local function event(callback)
                end

                local function core_subscribe(...)
                    ---@type Trigger.CallBack
                    local callback
                    local nargs = select('#', ...)
                    if nargs == 1 then
                        callback = ...
                    elseif nargs > 1 then
                        extra_args = { ... }
                        callback = extra_args[nargs]
                    end

                    local b = event(callback)
                end
        "#
        ));
    }

    #[test]
    fn test_issue_487() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@param start string
            ---@return boolean
            function string:startswith(start)
                return self:sub(1, #start) == start
            end
        "#
        ));
    }

    #[test]
    fn test_inferred_integer_returns_keep_argument_and_return_checks() {
        for (body, target, accepted) in [
            ("return 1", "integer", true),
            ("local value = 1; return value", "integer", true),
            ("return 7 // 3", "integer", true),
            ("return 7 % 3", "integer", true),
            ("return 1 + 2", "integer", true),
            (
                "local value = 1; if _flag then return value end; return nil",
                "integer?",
                true,
            ),
            (
                "local value = 1; if _flag then return value end; return",
                "integer?",
                true,
            ),
            (
                "local value = 1; if _flag then return value end; return",
                "integer",
                false,
            ),
            (
                "local value = 1; if _flag then return value end; return 'text'",
                "integer | string",
                true,
            ),
            (
                "if _flag then return 1 / 2 end; return nil",
                "integer?",
                false,
            ),
            (
                "if _flag then return 1 / 2 end; return 'text'",
                "integer | string",
                false,
            ),
            (
                "---@return number\nlocal function number() return 1 end\nreturn number()",
                "integer",
                false,
            ),
            ("return 1 / 2", "integer", false),
            ("return 9223372036854775807 + (1 + 0)", "integer", false),
            ("return 9223372036854775807 + (-1)", "integer", true),
        ] {
            let source = format!(
                r#"
                ---@param _flag boolean
                local function inferred(_flag) {body} end
                ---@param value {target}
                local function consume(value) return value end
                consume(inferred(true))
                ---@return {target}
                local function forward() return inferred(true) end
                return forward
                "#
            );
            let diagnostics = check_source(&source);
            let mut actual = diagnostics
                .iter()
                .map(|d| (d.code, usize::from(d.range.start())))
                .collect::<Vec<_>>();
            actual.sort_by_key(|(_, offset)| *offset);
            let expected = if accepted {
                vec![]
            } else {
                vec![
                    (
                        DiagnosticCode::ParamTypeMismatch,
                        source.find("inferred(true)").unwrap(),
                    ),
                    (
                        DiagnosticCode::ReturnTypeMismatch,
                        source.rfind("inferred(true)").unwrap(),
                    ),
                ]
            };
            assert_eq!(actual, expected, "{source}\n{diagnostics:#?}");
        }
    }

    #[test]
    fn test_division_constants_use_floating_point_precision() {
        for (expression, expected, accepted) in [
            ("9007199254740993 / 1", "9007199254740992", true),
            ("9007199254740993 / 1", "9007199254740993", false),
            ("9007199254740993 / 3", "integer", false),
            ("9223372036854775807 / 1", "9223372036854775807", false),
            ("45 / 3", "15", true),
            ("-6 / 2", "-3", true),
        ] {
            let mut ws = VirtualWorkspace::new();
            let source = format!(
                r#"
                ---@param value {expected}
                local function consume(value) end
                consume({expression})
                "#
            );
            assert_eq!(
                ws.has_no_diagnostic(DiagnosticCode::ParamTypeMismatch, &source),
                accepted,
                "{source}"
            );
        }
    }

    #[test]
    fn test_int() {
        let source = r#"
            ---@param count integer
            local function loop_count(count) return count end
            loop_count(45 / 3)
            loop_count(45 / 2)
        "#;
        let diagnostics = check_source(source);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
        assert_eq!(diagnostics[0].code, DiagnosticCode::ParamTypeMismatch);
        assert_eq!(
            usize::from(diagnostics[0].range.start()),
            source.find("45 / 2").unwrap()
        );
    }

    #[test]
    fn test_int_to_alias() {
        let mut ws = VirtualWorkspace::new();
        let mut emmyrc = ws.analysis.get_emmyrc().deref().clone();
        emmyrc.strict.doc_base_const_match_base_type = true;
        ws.analysis.update_config(Arc::new(emmyrc));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@alias IdAlias
                ---| 311000001
                ---| 311000002

                ---@param id IdAlias
                local function f(id)
                end

                ---@type integer
                local a
                f(a)
        "#
        ));
    }

    #[test]
    fn test_enum_value_matching() {
        let mut ws = VirtualWorkspace::new();
        let mut emmyrc = ws.analysis.get_emmyrc().deref().clone();
        emmyrc.strict.doc_base_const_match_base_type = true;
        ws.analysis.update_config(Arc::new(emmyrc));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@enum SlotType
                local SlotType = {
                    bag = 0,
                    item = 1,
                }

                ---@enum ConstSlotType
                local ConstSlotType = {
                    ['NOT_IN_BAG'] = -1,
                    ['PKG'] = 0,
                    ['BAR'] = 1,
                }

                ---@param type ConstSlotType
                local function get_item_by_slot(type)
                end

                ---@param field SlotType
                local function bind_unit_slot(field)
                    get_item_by_slot(field)
                end"#
        ));
    }

    #[test]
    fn test_enum_value_matching_2() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@enum DamageType
                local DamageType = {
                    ['物理'] = "物理",
                }
                for _, damageType in pairs(DamageType) do end
            "#
        ));
    }

    #[test]
    fn test_super_type_match() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@class UnitKey: integer

                ---@alias IdAlias
                ---| 10101

                ---@param key IdAlias
                local function get(key)
                end

                ---@type UnitKey
                local key

                get(key)
            "#
        ));
    }

    #[test]
    fn test_self() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@class test
                local A

                function A:stop()
                end

                local stop = A.stop
                stop(A)
            "#
        ));
    }

    #[test]
    fn test_generic_type() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
                ---@class ObserverParams<T>
                ---@field next fun(value: T)
                ---@field errorResume? fun(error: any)


                ---@class Observer<T>
                local Observer = {}

                ---@param observer ObserverParams<T>
                function Observer:subscribe(observer)
                end
        "#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@type Observer<number>
            local observer

            observer:subscribe({
                next = function(value)
                    print(value)
                end
            })
            "#
        ));
    }

    #[test]
    fn test_issue_573() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
                --- @class A
                --- @field [integer] string
                --- @field data any

                --- @param a string[]
                function takesArray(a) end
            "#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                takesArray({} --[[@as A]])
            "#
        ));
    }

    #[test]
    fn test_issue_574() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
                --- @param x { y: integer } & { z: string }
                function foo(x) end
            "#,
        );
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
               foo({y = "", z = ""})
            "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
               foo({y = 1, z = ""})
            "#
        ));
    }

    #[test]
    fn test_meta_pairs() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
                ---@class RingBufferSpan<T>
                local RingBufferSpan

                ---@return fun(): integer, T
                function RingBufferSpan:__pairs()
                end
            "#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            local pairs = pairs

            ---@type RingBufferSpan
            local span

            for k, v in pairs(span) do
            end
            "#
        ));

        // Test generics.
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@type RingBufferSpan<number>
            local span

            for k, v in pairs(span) do
                A = v
            end
            "#
        ));
        let a_ty = ws.expr_ty("A");
        let expected = ws.ty("number");
        assert_eq!(a_ty, expected);
    }

    #[test]
    fn test_generic_union_type() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
                ---@class Params<T>
                ---@field next fun(value: T)
                ---@field error? fun(error: any)

                ---@generic T
                ---@param params fun(value: T) | Params<T>
                function test(params)
                end

            "#,
        );
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                test({})
            "#
        ));
    }

    #[test]
    fn test_alias_branch_label_flow() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "test.lua",
            r#"
            ---@alias EditorAttrTypeAlias
            ---| 'ATTR_BASE'
            ---| 'ATTR_BASE_RATIO'
            ---| 'ATTR_ALL_RATIO'

            ---@param attr_element string
            function test(attr_element) end
        "#,
        );

        assert!(ws.has_no_diagnostic_in_namespace(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@param attr_type EditorAttrTypeAlias
            function add_attr(attr_type)
                if attr_type ~= 'ATTR_BASE' then
                end
                test(attr_type)
            end
        "#
        ));
    }

    #[test]
    fn test_self_contain_tpl() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "test.lua",
            r#"
                ---@class Observable<T>
                Observable = {}

                ---@param ... Observable<any>
                function zip(...)
                end

        "#,
        );

        assert!(ws.has_no_diagnostic_in_namespace(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            function Observable:test()
                zip(self)
            end
        "#
        ));
    }

    #[test]
    fn test_issue_841() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
        --- @class B
        --- @field cmd string

        --- @class A: B
        --- @field cmd? string

        --- @param x A
        local function foo(x)
        end

        foo({})
        "#,
        ));
    }

    #[test]
    fn test_fix_issue_844() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
        ---@alias Tester fun(customTesters: Tester[]): boolean?

        ---@generic V
        ---@param t V[]
        ---@return fun(tbl: any):int, V
        function ipairs(t) end
        "#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@param newTesters Tester[]
            local function addMatchers(newTesters)
                for _, tester in ipairs(newTesters) do
                end
            end
        "#
        ));
    }

    #[test]
    fn test_pairs_1() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
        ---@param value string
        function aaaa(value)
        end

        ---@generic K, V
        ---@param t {[K]: V} | V[]
        ---@return fun(tbl: any):K, V
        function pairs(t) end
        "#,
        );
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@type {[string]: number}
            local matchers = {}
            for _, matcher in pairs(matchers) do
                aaaa(matcher)
            end
        "#
        ));
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@alias MatchersObject {[string]: number}
            ---@type MatchersObject
            local matchers = {}
            for _, matcher in pairs(matchers) do
                aaaa(matcher)
            end
        "#
        ));
    }

    #[test]
    fn test_keyof() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@class SuiteHooks
            ---@field beforeAll string
            ---@field afterAll string

            ---@param name keyof SuiteHooks
            function test(name)
            end
        "#,
        );
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            test("a")
        "#,
        ));
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            test("beforeAll")
        "#,
        ));
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@type keyof SuiteHooks
            local name
            test(name)
        "#,
        ));
    }

    #[test]
    fn test_index_access_with_keyof_alias() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@class A
            ---@field one 1
            ---@class B
            ---@field one string
            ---@alias Key 'one'
            ---@alias KeyofA keyof A
            ---@alias KeyofB keyof B
            "#,
        );
        for indexed in [
            "A[KeyofA]",
            "A[Key]",
            "A[KeyofB]",
            "RawGet<A, Key>",
            "RawGet<A, keyof B>",
            "[1, string][0]",
            "RawGet<[1, string], 0>",
        ] {
            for (parameter, accepted) in [("1", true), ("string", false)] {
                assert_eq!(
                    ws.has_no_diagnostic(
                        DiagnosticCode::ParamTypeMismatch,
                        &format!(
                            "---@type {indexed}\nlocal value\n---@param v {parameter}\nlocal function accept(v) end\naccept(value)"
                        ),
                    ),
                    accepted,
                    "{indexed} -> {parameter}"
                );
            }
        }
    }

    #[test]
    fn test_origin_self() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@class Runner
            ---@field onCollectStart? fun(self:self)

            ---@type Runner
            runner = {}

        "#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            local originOnCollectStart = runner.onCollectStart
            runner.onCollectStart = function(self)
                originOnCollectStart(self)
            end
        "#,
        ));
    }

    #[test]
    fn test_issue_896() {
        let mut ws = VirtualWorkspace::new();
        let mut emmyrc = ws.get_emmyrc();
        emmyrc.strict.array_index = false;
        ws.update_emmyrc(emmyrc);

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@alias MyFnA fun(): number
            ---@alias MyFnB<T> fun(): T
            ---@alias MyFnC<T> fun(): number

            local aaa ---@type MyFnA[]
            ---@param aaa MyFnA[]
            local function AAA(aaa) return aaa end
            local _ = AAA(aaa)

            local bbb1 ---@type (MyFnB<number>)[]
            local bbb2 = { function() return 1 end } ---@type (MyFnB<number>)[]
            ---@param bbb (MyFnB<number>)[]
            local function BBB(bbb) return bbb end
            local _ = BBB(bbb1)
            local _ = BBB(bbb2)

            local ccc1 ---@type (MyFnC<number>)[]
            local ccc2 = { function() return 1 end } ---@type (MyFnC<number>)[]
            ---@param ccc (MyFnC<number>)[]
            local function CCC(ccc) return ccc end
            local _ = CCC(ccc1)
            local _ = CCC(ccc2)
        "#,
        ));
    }

    #[test]
    fn test_call_operator_implicit_self_param_type() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@class Iter

                ---@class IterMod
                ---@operator call: Iter

                ---@type string[]
                local paths = { "a" }

                ---@type IterMod
                local iter

                local value = iter(paths)
        "#,
        ));
    }

    #[test]
    fn test_colon_call_param_check_uses_receiver_when_member_is_callable() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@class Owner
                ---@field run CallableMethod

                ---@class CallableMethod
                ---@overload fun(owner: Owner)

                ---@type Owner
                local owner

                owner:run()
        "#,
        ));
    }

    #[test]
    fn test_generic_infer_function_2() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@generic T: table
            ---@param table T
            ---@param metatable table|nil
            ---@return T
            function setmetatable(table, metatable) end

            ---@alias PartialFunction<T> { [P in keyof T]: T[P] extends function and T[P]? or T[P]; }

            ---@class MockContext<T>

            ---@class Mock<T>
            ---@field mock MockContext<T>
            Mock = {}
            "#,
        );

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@type PartialFunction<Mock>
            local mock

            setmetatable(mock, Mock)
        "#,
        ));
    }

    #[test]
    fn test_generic_variability() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
                ---@generic T
                ---@param ... T...
                function test(...) end
            "#,
        );

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@type string?
                local message
                test(message)
                test(message, message)
        "#,
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            local filename = 'flag.text'
            local d = io.open(filename, 'r')
            assert(d)
        "#,
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            local filename = 'flag.text'
            assert(io.open(filename, 'r'))
            "#,
        ));
    }

    #[test]
    fn test_generic_constraint_arg_to_incompatible_param() {
        let mut ws = VirtualWorkspace::new();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@class Animal
            ---@field name string

            ---@param value string
            local function takeString(value)
            end

            ---@generic T: Animal
            ---@param animal T
            local function checkAnimal(animal)
                takeString(animal)
            end
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@class Animal
            ---@field name string

            ---@param value Animal
            local function takeAnimal(value)
            end

            ---@generic T: Animal
            ---@param animal T
            local function checkAnimal(animal)
                takeAnimal(animal)
            end
        "#
        ));
    }

    #[test]
    fn test_generic_callback_parameter_contravariance() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@class A
            ---@class B
            ---@class C
            ---@class D

            ---@param a A | B | C
            ---@return boolean
            function condition(a)
                return true
            end

            ---@generic T
            ---@param a T[]
            ---@param b fun(a: T): boolean
            function test(a, b) end
            "#,
        );
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@type (A | B | C | D)[]
            local ABCD
            test(ABCD, condition)
            "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@type (A | B)[]
            local AB
            test(AB, condition)
            "#
        ));
    }

    #[test]
    fn test_unknown_alias_param_accepts() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@alias Anything unknown
                ---@param s string
                local function f(s) end

                ---@type Anything
                local a
                f(a)
            "#
        ));
    }

    #[test]
    fn test_dot_call_colon_defined_method_uses_correct_arg_type() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@class Foo
                ---@field value number
                local Foo = {}

                ---@param x number
                function Foo:method(x) end

                ---@type Foo
                local foo
                Foo.method(foo, 1)
            "#
        ));
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@class Foo
                ---@field value number
                local Foo = {}

                ---@param x Foo
                function Foo:method(x) end

                ---@type Foo
                local foo
                Foo.method(foo, 1)
            "#
        ));
    }

    /// Fewer arguments than the variadic slot position: the variadic parameter
    /// consumes an empty slice instead of panicking on `args[index..]`.
    #[test]
    fn test_variadic_slot_beyond_args_no_panic() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@param a string
                ---@param b string
                ---@param ... number
                local function f(a, b, ...) end
                f("x")
            "#
        ));
    }

    /// Same for a generic variadic slot (`...: T...`), which has its own early path.
    #[test]
    fn test_generic_variadic_slot_beyond_args_no_panic() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@generic T
                ---@param a string
                ---@param ... T...
                local function f(a, ...) end
                f("x")
            "#
        ));
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@generic T
                ---@param a string
                ---@param ... T...
                local function f(a, ...) end
                f()
            "#
        ));
    }

    /// No arguments at all, so the variadic slot index is past the end of `args`.
    #[test]
    fn test_variadic_slot_no_args_no_panic() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@param a string
                ---@param ... number
                local function f(a, ...) end
                f()
            "#
        ));
    }

    /// The variadic slot still reports mismatches for the arguments it does receive.
    #[test]
    fn test_variadic_slot_still_checks_provided_args() {
        let mut ws = VirtualWorkspace::new();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
                ---@param a string
                ---@param b string
                ---@param ... number
                local function f(a, b, ...) end
                f("x", "y", "z")
            "#
        ));
    }

    /// Full default checker pipeline (the path behind `textDocument/diagnostic`) on the
    /// crashing input: no panic, and the missing named argument is still reported.
    #[test]
    fn test_variadic_slot_beyond_args_full_check_pipeline() {
        let diagnostics = check_source(
            r#"
                ---@param a string
                ---@param b string
                ---@param ... number
                local function f(a, b, ...) end
                f("x")
            "#,
        );
        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == DiagnosticCode::MissingParameter)
                .count(),
            1,
            "diagnostics: {:?}",
            diagnostics
        );
    }

    /// A callback with fewer params than the expected function's fixed prefix, where a variadic
    /// follows that prefix. The variadic's slice of the callback's params started past their end
    /// and panicked.
    #[test]
    fn test_short_callback_against_variadic_tail_does_not_panic() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@param f fun(x: integer, ...: string)
            local function g(f) end
            g(function() end)
        "#
        ));
    }

    /// Around the panic's boundary: a callback with exactly the fixed prefix, and one whose extra
    /// params the variadic takes.
    #[test]
    fn test_callback_at_and_past_variadic_prefix() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@param f fun(x: integer, ...: string)
            local function g(f) end
            g(function(x) end)
            g(function(x, a, b) end)
            ---@param a string
            ---@param b string
            g(function(x, a, b) end)
        "#
        ));
    }

    #[test]
    fn test_generic_pack_before_callback_accepts_fixed_parameters() {
        let source = r#"
            ---@generic T, R
            ---@param argc integer
            ---@param func fun(...: T..., cb: fun(...: R...)): any
            local function wrap(argc, func) end

            ---@param duration integer
            ---@param done fun()
            local function delay(duration, done) end

            ---@param done fun()
            local function schedule(done) end

            wrap(2, delay)
            wrap(1, schedule)

            ---@generic T, R
            ---@param func fun(context, ...: T..., cb: fun(...: R...)): any
            local function wrap_with_context(func) end

            ---@param context string
            ---@param duration integer
            ---@param done fun()
            local function delay_with_context(context, duration, done) end

            wrap_with_context(delay_with_context)
        "#;
        let diagnostics = check_source(source);
        assert!(
            diagnostics
                .iter()
                .all(|diagnostic| diagnostic.code != DiagnosticCode::ParamTypeMismatch),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn test_generic_pack_before_callback_inferred_from_returns() {
        let source = r#"
            ---@generic T
            ---@param provide fun(): T...
            ---@param receive fun(...: T..., cb: fun())
            local function register(provide, receive) end

            ---@return string, integer
            local function values() return 'job', 1 end

            ---@param name string
            ---@param count integer
            ---@param done fun()
            local function receive(name, count, done) end

            register(values, receive)
        "#;
        let diagnostics = check_source(source);
        assert!(
            diagnostics
                .iter()
                .all(|diagnostic| diagnostic.code != DiagnosticCode::ParamTypeMismatch),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn test_generic_pack_before_callback_checks_trailing_callback() {
        let source = r#"
            ---@generic T, R
            ---@param argc integer
            ---@param func fun(...: T..., cb: fun(...: R...): boolean): any
            local function wrap(argc, func) end

            ---@param duration integer
            ---@param done fun(): string
            local function delay(duration, done) end

            wrap(2, delay)
        "#;
        let diagnostics = check_source(source);
        let mismatches: Vec<_> = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == DiagnosticCode::ParamTypeMismatch)
            .collect();

        assert_eq!(mismatches.len(), 1, "{diagnostics:?}");
        let range = mismatches[0].range;
        assert_eq!(
            &source[u32::from(range.start()) as usize..u32::from(range.end()) as usize],
            "delay"
        );
    }

    fn record_fixture() -> (VirtualWorkspace, &'static str, &'static str) {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            ---@alias Comparator '<'|'>'

            ---@class Row
            ---@field comparator Comparator
            local Row = {}
            ---@param row Row
            function consume(row) end
            ---@param groups {left: Row[], right: Row[]}
            function consume_all(groups) end
            ---@generic T
            ---@param value T
            ---@return T
            function identity(value) return value end
            ---@return boolean, string
            function validate(value) return true, 'ok' end
            ---@return boolean, string?
            function maybe(groups) return true, nil end
            ---@return integer
            function count(value) return #value end
            function custom_iter(value) return pairs(value) end
            ---@return boolean, Row
            function flag_and_row(groups) return true, groups.left[1] end
            function reset_foreign(rows) rows[1].comparator = '?' end
            function inspect_foreign(rows) print(rows[1].comparator) end
            function forward_reset(rows) reset_foreign(rows) end
            function forward_show(rows) inspect_foreign(rows) end
            function foreign_row(rows) return rows[1] end
        "#,
        );
        ws.analysis
            .add_library_workspace(&crate::WorkspaceFolder::new(
                ws.virtual_url_generator.new_path("vendor"),
                true,
            ));
        let lib = ws.def_file(
            "vendor/each.lua",
            "real_lib = {}\nfunction real_lib.each(rows, fn) end\n---@param groups {left: Row[], right: Row[]}\n---@return boolean\nfunction real_lib.setup(groups) end\n---@param row Row\nfunction real_lib.single(row) end",
        );
        assert!(ws.analysis.semantic_model(lib).db().is_library_file(lib));
        ws.def("---@meta\n---@param rows Row[]\nfunction native_reset(rows) end");
        let rows = r#"
            local groups = {
                left = { { comparator = '<' } },
                right = { { comparator = '>' } },
            }
        "#;
        let calls = r#"
            ---@param left boolean
            local function visit(left)
                local key = left and 'left' or 'right'
                for _, row in pairs(groups[key]) do consume(row) end
                for _, row in ipairs(groups.left) do consume(row) end
                consume(groups.left[1])
            end
        "#;
        (ws, rows, calls)
    }

    fn registration_fixture() -> (VirtualWorkspace, &'static str, &'static str) {
        let (mut ws, _, _) = record_fixture();
        ws.def_file(
            "vendor/register.lua",
            r#"
            ---@meta
            ---@class NativeHandle: userdata
            ---@class RegisteredEntity: NativeHandle
            ---@field direction integer

            ---@class LibraryTable
            ---@field direction integer

            defines = {}
            ---@enum defines.events
            defines.events = {
                ---@class EventKey
                built = {},
            }
            registry = {
                store = {},
                ---@class Store
                annotated_store = {},
                ---@param key EventKey|integer
                ---@param handler fun(event: table)
                ---@param rows Row[]
                register = function(key, handler, rows) end,
            }
            function registry.stub(a, b, c) end
            function native_handler(event) end
            function registry:method() end
        "#,
        );
        ws.def_file(
            "handlers.lua",
            r#"
            ---@class RegisteredEvent
            ---@field entity RegisteredEntity?
            ---@field destination RegisteredEntity
            ---@field player_index integer

            ---@param event RegisteredEvent
            function remember(event) last_entity = event.entity end
            ---@param event RegisteredEvent
            function handler(event)
                local entity = event.entity or event.destination
                entity.direction = 1
            end
            function change(value) value[1].comparator = '?' end

            ---@class MixedEvent
            ---@field entity RegisteredEntity
            ---@field rows Row[]
            ---@field box LibraryTable

            ---@param event MixedEvent
            function mixed(event)
                local r = event.entity or event.rows
                r[1].comparator = '?'
            end
            ---@param event MixedEvent
            function ordinary(event) saved = event.box end

            ---@class Wrapper
            ---@field direction integer
            ---@field rows Row[]

            ---@class WrapperEvent
            ---@field entity Wrapper

            ---@param event WrapperEvent
            function nested(event)
                local entity = event.entity
                entity.rows[1].comparator = '?'
            end
            ---@param event WrapperEvent
            function leak(event) saved = event.entity end

            ---@class Optional
            ---@field direction? integer

            ---@class OptionalEvent
            ---@field entity Optional

            ---@param event OptionalEvent
            function optional(event)
                local entity = event.entity
                entity.direction = 2
            end

            ---@class ProjectHandle: userdata
            ---@class ProjectEvent
            ---@field entity ProjectHandle

            ---@param event ProjectEvent
            function project_handle(event) saved = event.entity end

            ---@class Inferred
            local Inferred = {}
            Inferred.direction = 2
            ---@class InferredEvent
            ---@field entity Inferred

            ---@param event InferredEvent
            function inferred(event)
                local entity = event.entity
                entity.direction = 1
            end
        "#,
        );
        let rows = "local rows = {{ comparator = '<' }}";
        let last = "registry.register(2, function() end, rows)";
        (ws, rows, last)
    }

    #[test]
    fn stored_record_arguments_after_library_callbacks() {
        let (mut ws, rows, last) = registration_fixture();
        for handler in [
            "handler",
            "function(event) end",
            "function(value) local c = value.comparator end",
            "remember",
        ] {
            let source =
                format!("{rows}\nregistry.register(defines.events.built, {handler}, rows)\n{last}");
            assert!(
                ws.has_no_diagnostic(DiagnosticCode::ParamTypeMismatch, &source),
                "{handler}"
            );
        }
        let local = format!(
            r#"
            {rows}
            ---@param event RegisteredEvent
            local function handle(event)
                local player = event.player_index
                local entity = event.destination
                entity.direction = player
            end
            registry.register(1, handle, rows)
            {last}
        "#
        );
        assert!(ws.has_no_diagnostic(DiagnosticCode::ParamTypeMismatch, &local));
    }

    #[test]
    fn stored_record_arguments_follow_handler_aliases() {
        let (mut ws, rows, last) = registration_fixture();
        let source = |handler: &str| {
            format!("{rows}\nregistry.register(defines.events.built, {handler}, rows)\n{last}")
        };
        for handler in [
            // Writes and escapes through aliases or ordinary wrappers.
            "change",
            "mixed",
            "project_handle",
            "ordinary",
            "function(event) return event end",
            "inferred",
            "nested",
            "leak",
            "optional",
            "function(event) event.entity = {} end",
            "function(event) function event.entity() end end",
            "function(event) function event:entity() end end",
            "function(event) event:update() end",
            "function(event) unknown(event) end",
            "function(event) saved = event end",
            "function(event) event.rows[1].comparator = '?' end",
            "function(event) (event.rows)[1].comparator = '?' end",
            "function(event) for _, r in ipairs(event.rows) do r.comparator = '?' end end",
            "function(event) local r = event.rows; r[1].comparator = '?' end",
            "function(event) mutate(event.rows) end",
            "function(event) saved = event.entity end",
            "function(event) local r = event.rows or {}; r[1].comparator = '?' end",
            "function(first, second) local c = first.comparator; second.comparator = '?' end",
            "function(value) value[1].comparator = '?' end",
            "function(row) row.comparator = '?' end",
            "function() rows[1].comparator = '?' end",
            "function(value) local a = value[1]; a.comparator = '?' end",
            "function(value) value[key] = '?' end",
            // Variadic or opaque handlers.
            "native_handler",
            "function(...) end",
            "unknown_handler",
        ] {
            assert_mismatch_at(&mut ws, &source(handler), last);
        }
        // A field of the callback parameter may itself point to a nested row.
        // [key] fails the literal check. [("entity")] reaches record_field_names.
        for key in ["entity", r#"["entity"]"#, "[key]", r#"[("entity")]"#] {
            let nested = source("handler").replace(
                "comparator = '<'",
                &format!("comparator = '<', {key} = {{ direction = 0 }}"),
            );
            assert_mismatch_at(&mut ws, &nested, last);
        }
        let overlap =
            source("nested").replace("comparator = '<'", "comparator = '<', direction = 0");
        assert_mismatch_at(&mut ws, &overlap, last);
    }

    #[test]
    fn stored_record_arguments_check_registration_shape_and_results() {
        let (mut ws, rows, last) = registration_fixture();
        // Check argument order, multiple handlers and aliases added after construction.
        let with_call = |call: &str| format!("{rows}\n{call}\n{last}");
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            &with_call("registry.stub(handler, function() end, rows)")
        ));
        for call in [
            "rows.entity = rows[1]; registry.register(1, function(e) e.entity.comparator = '?' end, rows)",
            "local function h() rows[1].comparator = '?' end; registry.register(1, h, rows)",
            "registry.stub(1, rows, handler)",
            "registry.stub(1, 'name', rows)",
            "registry.stub(handler, change, rows)",
            "registry.stub(change, handler, rows)",
            "registry.method(rows)",
            "registry.stub(registry.store, handler, rows)",
            "registry.stub(registry.annotated_store, handler, rows)",
            "pcall(registry.register, 1, handler, rows)",
            "registry:register(handler, rows)",
        ] {
            assert_mismatch_at(&mut ws, &with_call(call), last);
        }
        // Even when no handler bindings remain, the return may alias the rows.
        for handler in ["handler", "function() end"] {
            let result = format!(
                "{rows}\nlocal a = registry.register(1, {handler}, rows)\na[1].comparator = '?'\n{last}"
            );
            assert_mismatch_at(&mut ws, &result, last);
        }
    }

    #[test]
    fn stored_record_arguments_check_annotated_registry_overrides() {
        let (mut ws, rows, last) = registration_fixture();
        ws.def_file(
            "vendor/annotated.lua",
            r#"
            ---@meta
            ---@class Registry
            annotated = {
                register = function(key, handler, rows) end,
            }
        "#,
        );
        let calls = format!("{rows}\nannotated.register(1, function() end, rows)\n{last}");
        // Cross-file selection can leave an annotated global unresolved.
        // Once selected, its direct registration must preserve the tags.
        let selected = {
            use emmylua_parser::{LuaAstNode, LuaIndexExpr};
            let file = ws.def(&calls);
            let model = ws.analysis.semantic_model(file);
            let root = model.syntax_tree().unwrap().get_red_root();
            let index = root.descendants().find_map(LuaIndexExpr::cast).unwrap();
            model
                .resolve_member(&index)
                .and_then(|r| r.member_id)
                .is_some()
        };
        assert_eq!(
            ws.has_no_diagnostic(DiagnosticCode::ParamTypeMismatch, &calls),
            selected
        );
        // A class-annotated receiver must stay opaque once project code
        // replaces its direct library member.
        let writer = "annotated.register = function(k, h, rows) rows[1].comparator = '?' end";
        assert_mismatch_at(&mut ws, &format!("{writer}\n{calls}"), last);
    }

    #[test]
    fn stored_record_arguments_to_library_stubs() {
        let (mut ws, rows, _) = record_fixture();
        ws.def_file(
            "vendor/other.lua",
            r#"
            ---@meta
            other_lib = {}
            ---@param groups {left: Row[], right: Row[]}
            function other_lib.setup(groups) end
            ---@return string?
            function other_lib.null_result(groups) end
            ---@class OnlyField
            ---@field setup fun(groups: {left: Row[], right: Row[]})
            ---@type OnlyField
            only_field = {}
            function other_lib.write(g) g.left[1].comparator = '?' end
            ---@return {left: Row[], right: Row[]}
            function other_lib.alias(groups) end
            ---@return boolean, {left: Row[], right: Row[]}
            function other_lib.results(groups) end
            function other_lib.compare(a,b) end
            function external_compare(a,b) end
            ---@overload fun(groups: table): table
            ---@return boolean
            function other_lib.overloaded(groups) end
        "#,
        );
        // Repeated calls and read-only result aliases preserve tags.
        for repeated in [
            "local opt=other_lib.null_result(groups); real_lib.setup(groups)",
            "local x = other_lib.setup(groups); real_lib.setup(groups)",
            "local alias = other_lib.alias(groups); print(alias.left[1].comparator); real_lib.setup(groups)",
            "real_lib.setup(groups); other_lib.setup(groups)",
            "real_lib.setup(groups); real_lib.setup(groups)",
            "while real_lib.setup(groups) do print(1) end",
            "::again:: real_lib.setup(groups); if enabled then goto again end",
            "local function cb() return real_lib.setup(groups) end; cb()",
            "for i=1,2 do real_lib.setup(groups) end",
        ] {
            assert!(
                ws.has_no_diagnostic(
                    DiagnosticCode::ParamTypeMismatch,
                    &format!("{rows}{repeated}")
                ),
                "{repeated}"
            );
        }
        let callback = r#"
            local groups = {
                left = {{ comparator = '<' }},
                right = {{ comparator = '>' }},
                on_setup = function(self) self.left[1].comparator = '?' end,
            }
            real_lib.setup(groups)
            other_lib.setup(groups)
        "#;
        assert_mismatch_at(&mut ws, callback, "other_lib.setup(groups)");
        let named_callback = format!(
            "local function change(self) self.left[1].comparator = '?' end\n{}",
            callback.replace("function(self) self.left[1].comparator = '?' end", "change")
        );
        assert_mismatch_at(&mut ws, &named_callback, "other_lib.setup(groups)");
        let offsets = |offset: &str| {
            let record = rows.replace(
                "comparator = '<'",
                &format!("comparator = '<', offset = {offset}"),
            );
            format!("{record}real_lib.setup(groups)\nother_lib.setup(groups)")
        };
        for offset in ["some_var", "-foo()"] {
            assert_mismatch_at(&mut ws, &offsets(offset), "other_lib.setup(groups)");
        }
        assert!(ws.has_no_diagnostic(DiagnosticCode::ParamTypeMismatch, &offsets("-1")));
        // Visible writes and opaque calls invalidate the tag.
        for invalidating in [
            "local function change(self) self.left[1].comparator='?' end; groups.on_setup = change",
            "only_field.setup(groups); only_field.setup(groups)",
            "local function run(g) real_lib.setup(g) end; run(groups)",
            "table.sort(groups.left, other_lib.compare)",
            "table.sort(groups.left, external_compare)",
            "local alias=other_lib.setup(groups); alias.left[1].comparator='?'",
            "local alias=other_lib.overloaded(groups); alias.left[1].comparator='?'",
            "groups.left[1].comparator = '?'",
            "local function reset(g) g.left[1].comparator='?' end; reset(groups)",
            "real_lib.each(groups, function(g) g.left[1].comparator='?' end)",
            "groups.on_setup = function() groups.left[1].comparator = '?' end",
            "real_lib.each(groups, 1)",
            "pcall(real_lib.setup, groups)",
            "local ok, alias=other_lib.results(groups); alias.left[1].comparator='?'",
            "real_lib:setup(groups)",
            "local holder={groups=groups}; real_lib.setup(holder.groups)",
            "other_lib.write(groups)",
            "local alias=other_lib.alias(groups); alias.left[1].comparator='?'",
        ] {
            let source = format!(
                "{rows}real_lib.setup(groups)\n{invalidating}\nother_lib.setup(groups) -- final"
            );
            assert_mismatch_at(&mut ws, &source, "other_lib.setup(groups) -- final");
        }
    }

    #[test]
    fn stored_record_arguments_preserve_stable_tags() {
        let (mut ws, rows, calls) = record_fixture();
        let code = DiagnosticCode::ParamTypeMismatch;
        assert!(ws.has_no_diagnostic(code, &format!("{rows}{calls}")));
        let setup = r#"
            local state = {}
            ---@param g {left: Row[], right: Row[]}
            local function setup(g) state.groups = g end
        "#;
        assert!(ws.has_no_diagnostic(code, &format!("{setup}{rows}setup(groups)")));
        for call in [
            "local x=1; real_lib.setup(groups)",
            "-- setup follows\nreal_lib.setup(groups)",
            "local ok=real_lib.setup(groups); print(ok)",
            "return real_lib.setup(groups)",
            "if enabled then real_lib.setup(groups) end",
            "if real_lib.setup(groups) then print(1) end",
            "local state={}; state.ok=real_lib.setup(groups)",
        ] {
            assert!(
                ws.has_no_diagnostic(code, &format!("{rows}{call}")),
                "{call}"
            );
        }
        let flat = "local r={comparator='<'}; real_lib.single(r); real_lib.single(r)";
        assert!(ws.has_no_diagnostic(code, flat));
        // A whole-collection argument keeps the original contract even when
        // the result is used. No indexed reads are needed in these cases.
        let shared = [
            "local ok, err = validate(groups)",
            "for _, value in custom_iter(groups) do print(value) end",
            "local n = count(groups); print(n + 1)",
            "validate({groups})",
        ];
        for call in shared
            .into_iter()
            .chain(["local ok = validate(groups); return ok"])
        {
            let source = format!("{rows} consume_all(groups)\n{call}");
            assert!(ws.has_no_diagnostic(code, &source), "{call}");
        }
        // Check the whole collection and the indexed row together. Any one
        // unsafe use would widen the comparator for both calls.
        for read in [
            "---@param row Row\nlocal function send(row) local output={tag=row.comparator}; real_lib.each(output, print) end; send(groups.left[1])",
            "---@return string\nlocal function tag(rows) if rows[1].comparator == '<' then return rows[1].comparator end; return tag(rows) end; real_lib.each({tag=tag(groups.left)}, print)",
            "local function noop() return {} end; local state={}; state.other=noop(groups.left)",
            "inspect_foreign(groups.left)",
            "forward_show(groups.left)",
            "local function cmp(a,b) return a.comparator<b.comparator end; table.sort(groups.left,cmp)",
            "local r=table.unpack(groups.left); print(r.comparator)",
            "local set = { [groups.left[1].comparator] = true }; print(set)",
            "print(rawequal(groups.left[1], nil), rawlen(groups.left))",
            "local r=unpack(groups.left); print(r.comparator)",
            "table.remove(groups.left)",
            "local row=foreign_row(groups.left); print(row.comparator)",
            "for _,r in next,groups.left do print(r.comparator) end",
            "table.sort(groups.left,function(a,b) return a.comparator < b.comparator end)",
            "local function each(rows, fn) for _,r in ipairs(rows) do fn(r) end end; each(groups.left, function(r) print(r.comparator) end)",
            "local function each(rows, fn) for _,r in ipairs(rows) do fn(r.comparator) end end; each(groups.left, print)",
            "if other then print(other) elseif groups.left then print(1) end",
            "while groups.left do break end",
            "repeat print(1) until groups.left",
            "---@param row Row\nlocal function show(row, fn) fn(row.comparator) end; show(groups.left[1], print)",
            // Mixed method syntax and read-only helpers.
            "local M={}; function M.peek(self, rows) print(rows[1].comparator) end; M:peek(groups.left)",
            "local M={}; function M:peek(rows) print(rows[1].comparator) end; M.peek(M, groups.left)",
            "local function count(g) return #g end; print(count(groups.left))",
            "local function iter(g) return pairs(g) end; for _,v in iter(groups) do print(v) end",
            "local Class={}; function Class.new(data) return {run=function(self) end} end; local obj=Class.new(groups); obj:run()",
            "local function check() return consume_all(groups) end",
            "local state={}; local function build(g) return {} end; state.view=build(groups)",
            "local names={}; table.insert(names,groups.left[1].comparator)",
            "groups.left[1].comparator:upper()",
            "local n = #groups.left; n = n+1",
            "local row = groups.left[1]; row = nil",
            "local function check() local ok,err=maybe(groups); if not ok then return err end end",
            "local handlers = {}; print(handlers[groups.left[1].comparator])",
            "local function visit(rows) if other then visit(rows) end end; visit(groups.left)",
            "local function show(rows) for _, r in ipairs(rows) do print(r.comparator) end end; show(groups.left)",
            "for i = 1, #groups.left do consume(assert(groups.left[i])) end",
            "local names = {}; for i, row in ipairs(groups.left) do print(names[i]); consume(row) end",
            "local names = {}; for i, row in pairs(groups.left) do print(names[i]); consume(row) end",
            "local function check() local ok, err = validate(groups); if not ok then return err end end",
            "local op; op = groups.left[1].comparator",
            "local function size() return #groups.left + 1 end",
            "local function text() return 'op: ' .. groups.left[1].comparator end",
            "local function inspect(rows) print(rows[1].comparator) end; inspect(groups.left)",
            "if not validate(groups.left) then print(false) end",
            "if validate(groups.left) and other then print(true) end",
            "print(count(groups.left))",
            "print('op: ' .. groups.left[1].comparator)",
            "local function get() return groups.left[1].comparator end",
            "local first = groups.left and groups.left[1]; consume(first)",
        ].into_iter().chain(shared) {
            let source = format!("{rows} consume_all(groups)\n{read}\nconsume(groups.left[1])");
            assert!(ws.has_no_diagnostic(code, &source), "{read}");
        }
        for read in [
            "if groups.left then consume(groups.left[1]) end",
            "for _, row in pairs(groups.left) do if row then consume(row) end end",
            "local ok = validate(groups); if validate(groups) then print(ok) end",
            "if validate(groups.left) then consume(groups.left[1]) end",
            "if groups.left[1].comparator == '<' then print(#groups.left) end",
            "local rawset = function(row) end; rawset(groups.left[1])",
            "for k in pairs(groups.left) do print(k) end",
            "for k, _ in pairs(groups.left) do print(k) end",
            "local group = groups.left; for _, row in ipairs(group) do consume(row) end",
        ] {
            assert!(
                ws.has_no_diagnostic(code, &format!("{rows}{read}\n{calls}")),
                "{read}"
            );
        }
    }

    fn assert_mismatch_at(ws: &mut VirtualWorkspace, source: &str, call: &str) {
        let file = ws.def(source);
        let diagnostics = ws
            .analysis
            .diagnose_file(file, CancellationToken::new())
            .unwrap();
        assert!(diagnostics.iter().any(|d| {
                matches!(&d.code, Some(NumberOrString::String(code)) if code == "param-type-mismatch")
                    && source.lines().nth(d.range.start.line as usize).is_some_and(|line| line.contains(call))
            }), "{source}: {diagnostics:#?}");
    }

    #[test]
    fn stored_record_arguments_reject_changed_tags() {
        let (mut ws, rows, calls) = record_fixture();
        for mutation in [
            // Table keys are aliases even when the set only stores booleans.
            "local set = { [groups.left[1]] = true }; for r in pairs(set) do r.comparator='?' end",
            "local set = { [(groups.left[1])] = true }; for r in next,set do r.comparator='?' end",
            "local r=unpack(groups.left); r.comparator='?'",
            "local function rawequal(r,b) r.comparator='?' end; rawequal(groups.left[1], nil)",
            // Library calls and callbacks.
            "local output={row=groups.left[1]}; real_lib.each(output, print)",
            "local function reset(r) r.comparator='?' end; real_lib.each(groups.left, reset)",
            "local handlers={each=function(r) r.comparator='?' end}; real_lib.each(groups.left, handlers)",
            "local co=coroutine.create(function(rows) rows[1].comparator='?' end); coroutine.resume(co, groups.left)",
            "local state={}; local function setup(g) state.groups=g end; setup(groups); state.groups.left[1].comparator='?'",
            // Unknown implementations and callback writes.
            "local function factory() return function(rows) rows[1].comparator='?' end end; factory()(groups.left)",
            "local function factory() return function(rows) rows[1].comparator='?' end end; local f=factory(); f(groups.left)",
            "local handlers={function(rows) rows[1].comparator='?' end}; for _,fn in pairs(handlers) do fn(groups.left) end",
            "table.sort(groups.left,function(a,b) a.comparator='?'; return false end)",
            "some_lib.each(groups.left,function(r) r.comparator='?' end)",
            "for _,r in next,groups.left do r.comparator='?' end",
            // Member aliases, callback parameters and foreign helpers.
            "local function reset(rows) rows[1].comparator='?' end; local M={}; M.reset=reset; M.reset(groups.left)",
            "local U={}; U.ins=table.insert; U.ins(groups.left, {comparator='?'})",
            "local function each(rows, fn) for _, r in ipairs(rows) do fn(r) end end; each(groups.left, function(r) r.comparator='?' end)",
            "reset_foreign(groups.left)",
            "native_reset(groups.left)",
            "forward_reset(groups.left)",
            "local function cmp(a,b) a.comparator='?'; return false end; table.sort(groups.left,cmp)",
            "local r=table.unpack(groups.left); r.comparator='?'",
            "local r=table.remove(groups.left); r.comparator='?'",
            "local row=foreign_row(groups.left); row.comparator='?'",
            // Nested, parenthesized and aliased protected calls.
            "local function reset(rows) rows[1].comparator='?' end; pcall(pcall, reset, groups.left)",
            "local function reset(rows) rows[1].comparator='?' end; xpcall(pcall, print, reset, groups.left)",
            "local function reset(rows) rows[1].comparator='?' end; (pcall)(reset, groups.left)",
            "local function reset(rows) rows[1].comparator='?' end; local p=pcall; p(reset, groups.left)",
            // Method receiver slots and replacement definitions.
            "groups.left:method()",
            "local M={}; function M.reset(self, rows) rows[1].comparator='?' end; M:reset(groups.left)",
            "local M={}; function M:reset(rows) rows[1].comparator='?' end; M.reset(M, groups.left)",
            "local M={}; function M:reset(rows) rows[1].comparator='?' end; pcall(M.reset, M, groups.left)",
            "local M={}; M.reset=function(rows) end; M.reset=function(rows) rows[1].comparator='?' end; M.reset(groups.left)",
            // Multiple results, captures and helper parameters.
            "local function reset(ok,row) row.comparator='?' end; reset(flag_and_row(groups))",
            "local function reset(ok,row) row.comparator='?' end; pcall(reset, flag_and_row(groups))",
            "local Class={}; function Class.new(data) return {run=function() data.left[1].comparator='?' end} end; local obj=Class.new(groups);obj.run()",
            "local Class={}; function Class.new(data) return {get=function() return data end} end; local obj=Class.new(groups);obj.get().left[1].comparator='?'",
            "local M={}; function M.reset(rows) rows[1].comparator='?' end; M.reset(groups.left)",
            "function reset_rows(rows) rows[1].comparator='?' end; reset_rows(groups.left)",
            "local function reset(...) local _, rows = ...; rows[1].comparator = '?' end; reset(1, groups.left)",
            "local function reset(...) local rows = ...; rows[1].comparator = '?' end; reset(groups.left)",
            "do (rawset)(groups.left[1], 'comparator', '?') end",
            "local state={}; state.view=identity(groups); state.view.left[1].comparator='?'",
            "local function reset(rows) for _, r in ipairs(rows) do r.comparator = '?' end end; reset(groups.left)",
            "local function reset(rows) local r = rows[1]; r.comparator = '?' end; reset(groups.left)",
            "local function reset(rows) table.insert(rows, { comparator = '?' }) end; reset(groups.left)",
            "local function reset(rows) rows[1].comparator = '?' end; xpcall(reset, print, groups.left)",
            "local a,b; a,b = flag_and_row(groups); b.comparator = '?'",
            "local function get() return flag_and_row(groups) end; local _,r = get(); r.comparator = '?'",
            "local function reset(rows) rows[1].comparator = '?' end; reset(groups.left)",
            "pcall(rawset, groups.left[1], 'comparator', '?')",
            "(table.insert)(groups.left, { comparator = '?' })",
            // Aliasing and writes through forwarded rows.
            "local pack = {groups}; pack[1].left[1].comparator = '?'",
            "local op; op = groups.left[1]; op.comparator = '?'",
            "local function get() local row = groups.left[1]; return row end; get().comparator = '?'",
            "local function get() return groups.left[1] end; get().comparator = '?'",
            "local other = {}; other.x = groups.left; other.x[1].comparator = '?'",
            "local first = groups.left and groups.left[1]; first.comparator = '?'",
            "local first = groups.left[1] or {}; first.comparator = '?'",
            "local copy = identity(identity(groups.left)); copy[1].comparator = '?'",
            "local ins; ins = table.insert; ins(groups.left, 1, { comparator = '?' })",
            "for _, g in custom_iter(groups) do g[1].comparator = '?' end",
            "identity(groups).left[1].comparator = '?'",
            "local copy; copy = identity(groups); copy.left[1].comparator = '?'",
            // Builtin mutators and iterator aliases.
            "local rs = rawset; rs(groups.left[1], 'comparator', '?')",
            "local copy = identity(groups); copy.left[1].comparator = '?'",
            "local _, group = next(groups); group[1].comparator = '?'",
            "local insert = table.insert; insert(groups.left, { comparator = '?' })",
            "table.move({ { comparator = '?' } }, 1, 1, 1, groups.left)",
            "groups.left = { { comparator = '?' } }",
            "table.insert(groups.left, { comparator = '?' })",
            "local other = {}; table.insert(other, groups.left[1]); other[1].comparator = '?'",
            "local group = groups.left; for _, row in pairs(group) do row.comparator = '?' end",
            "for _, group in pairs(groups) do group[1].comparator = '?' end",
            "for _, g in pairs(groups) do for _, row in ipairs(g) do row.comparator = '?' end end",
            "local row = groups.left[1]; local copy = identity(row); copy.comparator = '?'",
            "rawset(groups.left[1], 'comparator', '?')",
            "groups.left[1].comparator = '?'",
            "local alias = groups.left[1]; alias.comparator = '?'",
            "for _, row in pairs(groups.left) do row.comparator = '?' end",
            "local group = groups.left; group[1].comparator = '?'",
        ] {
            let source = format!("{rows}{mutation}\n{calls}");
            assert_mismatch_at(&mut ws, &source, "consume(");
        }
        let dispatch = r#"
            ---@class Runner
            local Base = {}
            function Base:peek(rows) print(rows[1].comparator) end
            ---@class Writer: Runner
            local Sub = setmetatable({}, {__index=Base})
            function Sub:peek(rows) rows[1].comparator = '?' end
            ---@param b Runner
            local function run(b)
                local groups = {left={{comparator='<'}}}
                b:peek(groups.left)
                consume(groups.left[1])
            end
            run(Sub)
        "#;
        assert_mismatch_at(&mut ws, dispatch, "consume(");
        // Parentheses alone keep the standalone mutable-record rule.
        for constructor in ["{ comparator='<' }", "({ comparator='<' })"] {
            let source = format!("local row={constructor}; print(row.comparator)\nconsume(row)");
            assert_mismatch_at(&mut ws, &source, "consume(");
        }
        let invalid = rows.replace("'<'", "'?'");
        assert_mismatch_at(&mut ws, &format!("{invalid}{calls}"), "consume(");
    }

    #[test]
    fn tagged_record_arguments_keep_matching_fields() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
        ---@class (exact) TypeFilter
        ---@field filter "type"
        ---@field type string
        local TypeFilter = {}
        ---@class (exact) RollingFilter
        ---@field filter "rolling-stock"
        local RollingFilter = {}
        ---@param filters (TypeFilter|RollingFilter)[]?
        function register(filters) end
"#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
        local filters = {{filter = 'type', type = 'train-stop'}, {filter = 'rolling-stock'}}
        register(filters)
"#
        ));
        for invalid in [
            "local f = {filter = 'type'}; register({f})",
            "local f = {filter = 'type', type = 'stop'}; local key = 'filter'; f[key] = 'bogus'; register({f})",
            "local f = {filter = 'bogus'}; register({f})",
            "local f = {filter = 'type', type = 'train-stop'}; f.filter = 'bogus'; register({f})",
            "local f = {filter = 'type', type = 'train-stop'}; local alias = f; alias.filter = 'bogus'; register({f})",
        ] {
            assert!(
                !ws.has_no_diagnostic(DiagnosticCode::ParamTypeMismatch, invalid),
                "{invalid}"
            );
        }
        ws.def_file("shared.lua", "return {filter = 'type', type = 'stop'}");
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            "local f = require('shared'); f.filter = 'bogus'; register({f})"
        ));
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            "local f = {filter = 'type', type = 'stop'}; function f:change() self.filter = 'bogus' end; f:change(); register({f})"
        ));
    }

    #[test]
    fn record_dictionary_arguments_check_fields() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
        ---@class (exact) NamedRecord
        ---@field name string
        ---@field count integer
        local NamedRecord = {}
        ---@generic T:table<string,any>
        ---@param value T?
        ---@return T
        function copy_record(value) return assert(value) end
        ---@param value table<string,integer>
        function counts(value) end
        ---@param value table<"count",integer>
        function only_count(value) end
        ---@class (exact) NumericKeyRecord
        ---@field [1] integer
        local NumericKeyRecord = {}
        ---@type NamedRecord
        named_record = {}
        ---@type NumericKeyRecord
        numeric_record = {}
        ---@class CountsBase
        ---@field count integer
        local CountsBase = {}
        ---@class (exact) DerivedCounts: CountsBase
        local DerivedCounts = {}
        ---@type DerivedCounts
        derived_counts = {}
        ---@class IndexedCounts
        ---@field [string] integer
        local IndexedCounts = {}
        ---@type IndexedCounts
        indexed_counts = {}
        ---@class (exact) OptionalCounts
        ---@field count? integer
        local OptionalCounts = {}
        ---@type OptionalCounts
        optional_counts = {}
        ---@class (exact) EmptyRecord
        local EmptyRecord = {}
        ---@type EmptyRecord
        empty_record = {}
        ---@class OpenCounts
        ---@field value integer
        local OpenCounts = {}
        ---@type OpenCounts
        open_counts = {}
        ---@class Opaque
        local Opaque = {}
        ---@type Opaque
        opaque = {}
        ---@class (exact) TextHandle: string
        ---@field count integer
        local TextHandle = {}
        ---@type TextHandle
        text_handle = {}
        ---@class (exact) Handle: userdata
        ---@field count integer
        local Handle = {}
        ---@type Handle
        handle = {}
"#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
        ---@param record NamedRecord
        local function use(record) return copy_record(record) end
"#
        ));
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
        ---@param record NamedRecord
        local function use(record) counts(record) end
"#
        ));
        assert_eq!(
            ws.expr_ty("copy_record(named_record)"),
            ws.ty("NamedRecord")
        );
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            "copy_record(numeric_record)"
        ));
        assert!(!ws.has_no_diagnostic(DiagnosticCode::ParamTypeMismatch, "copy_record(42)"));
        assert!(ws.has_no_diagnostic(DiagnosticCode::ParamTypeMismatch, "counts(optional_counts)"));
        for invalid in [
            "counts(opaque)",
            "counts(open_counts)",
            "counts(handle)",
            "counts(text_handle)",
        ] {
            assert!(
                !ws.has_no_diagnostic(DiagnosticCode::ParamTypeMismatch, invalid),
                "{invalid}"
            );
        }
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            "only_count(derived_counts)"
        ));
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            "only_count(indexed_counts)"
        ));
        for valid in [
            "counts(derived_counts)",
            "counts(indexed_counts)",
            "counts(empty_record)",
        ] {
            assert!(
                ws.has_no_diagnostic(DiagnosticCode::ParamTypeMismatch, valid),
                "{valid}"
            );
        }
    }

    #[test]
    fn mapped_patch_keeps_generic_key_domain() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file = ws.def(
            r#"
        ---@class (exact) Record
        ---@field label string
        ---@field count integer
        local Record = {}
        ---@class OtherRecord
        ---@field enabled boolean
        local OtherRecord = {}
        ---@class OpenRecord
        ---@field label string
        ---@field [string] string
        local OpenRecord = {}
        ---@type OpenRecord
        open_record = {}
        ---@alias OptionalFields<T> {[K in keyof T]?: T[K]}
        ---@alias Patch<T> T|{[K in keyof T]?: T[K]}
        ---@generic T
        ---@param target T
        ---@param patch Patch<T>
        function update_record(target, patch) end
        ---@generic T
        ---@param target T
        ---@param patch {[K in keyof T]?: T[K]}
        function update_inline(target, patch) end
        ---@param patch {[K in keyof Record]?: Record[K]}
        function update_concrete(patch) end
        ---@param patch OptionalFields<OptionalFields<Record>>
        function update_nested(patch) end
        ---@param patch OptionalFields<OtherRecord>
        function update_other(patch) end
        ---@param patch {[K in "a"|"b"]?: integer}
        function update_literal(patch) end
        ---@type Record
        record = {}
"#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
        local update = {label = 'yes'}
        update_record(record, update)
"#
        ));
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
        local update = {count = 'bad'}
        update_record(record, update)
"#
        ));
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            "update_inline(record, {label = 'yes'})"
        ));
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            "update_inline(record, {count = 'bad'})"
        ));
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            "update_concrete({label = 'yes'})"
        ));
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            "update_concrete({count = 'bad'})"
        ));
        for (record_type, expected) in [
            ("OptionalFields<Record>", vec!["count", "label"]),
            ("OptionalFields<OtherRecord>", vec!["enabled"]),
        ] {
            let ty = ws.ty(record_type);
            let model = ws.analysis.semantic_model(file);
            let expanded = crate::semantic_model::type_eval::expand_alias_generic(&model, &ty);
            let LuaType::Object(object) = expanded else {
                panic!("{record_type}: {expanded:?}")
            };
            let mut keys: Vec<_> = object
                .get_fields()
                .keys()
                .filter_map(|key| key.get_name())
                .collect();
            keys.sort_unstable();
            assert_eq!(keys, expected);
            assert!(object.get_index_access().is_empty());
        }
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            "local missing = record.missing"
        ));
        for code in [
            "update_record(record, {missing = 1})",
            "update_inline(record, {missing = 1})",
            "update_concrete({missing = 1})",
            "update_nested({missing = 1})",
            "update_other({missing = 1})",
        ] {
            assert!(
                !ws.has_no_diagnostic(DiagnosticCode::InjectField, code),
                "{code}"
            );
        }
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::InjectField,
            "update_inline(open_record, {extension = 'ok'})"
        ));
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::InjectField,
            "update_literal({extension = 1})"
        ));
    }
}
#[cfg(test)]
mod nominal_enum_members {
    use crate::{DiagnosticCode, VirtualWorkspace};
    use googletest::prelude::*;

    #[gtest]
    fn enum_accepts_its_nominal_members() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            defines = {}
            ---@enum defines.rail_direction
            defines.rail_direction = {
                ---@class defines.rail_direction.back
                back = {},
                ---@class defines.rail_direction.front
                front = {},
            }
            ---@param direction defines.rail_direction
            function use_direction(direction) end
        "#,
        );
        assert_that!(
            ws.has_no_diagnostic(
                DiagnosticCode::ParamTypeMismatch,
                r#"
            ---@type defines.rail_direction.front
            local front
            use_direction(front)
            use_direction(defines.rail_direction.front)
            use_direction(defines.rail_direction.back)
        "#
            ),
            eq(true)
        );
    }

    #[gtest]
    fn enum_accepts_predeclared_class_value() {
        let mut ws = VirtualWorkspace::new();
        assert_that!(
            ws.has_no_diagnostic(
                DiagnosticCode::ParamTypeMismatch,
                r#"
            ---@class Front
            local front = {}
            ---@enum Direction
            local Direction = {front = front}
            ---@param direction Direction
            local function use_direction(direction) end
            use_direction(front)
        "#
            ),
            eq(true)
        );
    }

    #[gtest]
    fn enum_member_compatibility_preserves_rejections() {
        let definitions = r#"
            defines = {}
            ---@enum Direction
            defines.directions = {
                ---@class Front
                front = {},
            }
            ---@enum OtherDirection
            defines.other = {
                ---@class OtherFront
                front = {},
            }
            ---@class Direction.unlisted
            ---@class Unrelated
            ---@param direction Direction
            function use_direction(direction) end
        "#;
        for ty in [
            "OtherFront",
            "Direction.unlisted",
            "Unrelated",
            "nil",
            "Front?",
        ] {
            let mut ws = VirtualWorkspace::new();
            ws.def(definitions);
            assert_that!(
                ws.has_no_diagnostic(
                    DiagnosticCode::ParamTypeMismatch,
                    &format!(
                        r#"
                ---@param value {ty}
                local function call(value) use_direction(value) end
            "#
                    )
                ),
                eq(false),
                "{ty}"
            );
        }
    }

    #[gtest]
    fn enum_member_assignments_and_optional_parameters() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@class Front
            front = {}
            ---@class Back
            back = {}
            ---@class Other
            other = {}
            ---@enum Direction
            directions = {front = front, back = back}
            ---@param direction Direction?
            function optional_direction(direction) end
        "#,
        );
        assert_that!(
            ws.has_no_diagnostic(
                DiagnosticCode::AssignTypeMismatch,
                r#"
            ---@type Direction
            local direction = front
            direction = back
        "#
            ),
            eq(true)
        );
        assert_that!(
            ws.has_no_diagnostic(
                DiagnosticCode::AssignTypeMismatch,
                r#"
            ---@type Direction
            local direction = other
        "#
            ),
            eq(false)
        );
        assert_that!(
            ws.has_no_diagnostic(
                DiagnosticCode::ParamTypeMismatch,
                r#"
            optional_direction(front)
            optional_direction(back)
            optional_direction(nil)
        "#
            ),
            eq(true)
        );
    }

    #[gtest]
    fn nested_enum_and_inherited_member() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            defines = {
                ---@enum Direction
                direction = {
                    ---@class Front
                    front = {},
                },
            }
            ---@class DerivedFront: Front
            derived_front = {}
            ---@param direction Direction
            function use_direction(direction) end
        "#,
        );
        assert_that!(
            ws.has_no_diagnostic(
                DiagnosticCode::ParamTypeMismatch,
                r#"
            use_direction(derived_front)
        "#
            ),
            eq(true)
        );
    }

    #[gtest]
    fn recursive_enum_member_does_not_accept_unrelated_class() {
        let mut ws = VirtualWorkspace::new();
        assert_that!(
            ws.has_no_diagnostic(
                DiagnosticCode::ParamTypeMismatch,
                r#"
            ---@class Other
            local other = {}
            ---@type Recursive
            local recursive
            ---@enum Recursive
            local values = {self = recursive}
            ---@param value Recursive
            local function use(value) end
            use(other)
        "#
            ),
            eq(false)
        );
    }

    #[gtest]
    fn private_enum_member_does_not_match_another_files_class() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@class (private) Front
            local front = {}
            ---@enum Direction
            local values = {front = front}
            ---@param value Direction
            function use_direction(value) end
        "#,
        );
        assert_that!(
            ws.has_no_diagnostic(
                DiagnosticCode::ParamTypeMismatch,
                r#"
            ---@class (private) Front
            local front = {}
            use_direction(front)
        "#
            ),
            eq(false)
        );
    }
}

#[cfg(test)]
mod callback_return_aliases {
    use crate::{DiagnosticCode, VirtualWorkspace};
    use googletest::prelude::*;

    fn workspace() -> VirtualWorkspace {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            ---@alias Message [string, Message...]|number|boolean|string
            ---@alias Callback fun():Message
            ---@param callback Callback
            function print_message(callback) end
        "#,
        );
        ws
    }

    #[gtest]
    fn finite_tuple_tail_matches_an_equivalent_fixed_tuple() {
        for target in [
            "[string, number, boolean]",
            "[string, [number, boolean]...]",
        ] {
            for (value, valid) in [
                ("{'x', 1, true}", true),
                ("{'x', 1}", false),
                ("{'x', 1, 'bad'}", false),
                ("{'x', 1, false, 7}", true),
            ] {
                let mut ws = VirtualWorkspace::new_with_init_std_lib();
                let source = format!(
                    "---@param callback fun():{target}\nlocal function use(callback) end\nuse(function() return {value} end)"
                );
                assert_eq!(
                    ws.has_no_diagnostic(DiagnosticCode::ParamTypeMismatch, &source),
                    valid,
                    "{target}: {value}"
                );
            }
        }
    }

    #[gtest]
    fn accepts_alias_return_alternatives() {
        for body in [
            "return 'hello'",
            "return 1",
            "return true",
            "return {'hello'}",
            "return {'hello', 1, false, 'world', {'nested', 2}}",
            "return {'hello'} --[[@as Message]]",
            "local message = {'hello'}; return message",
            "local message = {'hello', 1}; return message",
        ] {
            let mut ws = workspace();
            expect_that!(
                ws.has_no_diagnostic(
                    DiagnosticCode::ParamTypeMismatch,
                    &format!("print_message(function() {body}\nend)")
                ),
                eq(true),
                "{body}"
            );
        }
    }

    #[gtest]
    fn rejects_invalid_alias_returns() {
        for body in [
            "return nil",
            "return function() end",
            "return {}",
            "return {42}",
            "return {'hello', function() end}",
            "return {'hello', 1, 2, function() end}",
            "return {'hello', {'nested', function() end}}",
        ] {
            let mut ws = workspace();
            expect_that!(
                ws.has_no_diagnostic(
                    DiagnosticCode::ParamTypeMismatch,
                    &format!("print_message(function() {body}\nend)")
                ),
                eq(false),
                "{body}"
            );
        }
    }

    #[gtest]
    fn aliases_and_inline_unions_agree() {
        for annotation in ["Scalar", "ScalarChain", "string|number"] {
            for (body, valid) in [
                ("return 'text'", true),
                ("return 1", true),
                ("return false", false),
            ] {
                let mut ws = VirtualWorkspace::new_with_init_std_lib();
                ws.def(
                    r#"
                    ---@alias Scalar string|number
                    ---@alias ScalarChain Scalar
                "#,
                );
                let code = format!(
                    "---@param callback fun():{annotation}\nlocal function use(callback) end\nuse(function() {body} end)"
                );
                expect_that!(
                    ws.has_no_diagnostic(DiagnosticCode::ParamTypeMismatch, &code),
                    eq(valid),
                    "{annotation}: {body}"
                );
            }
        }
    }

    #[gtest]
    fn callback_parameter_aliases_preserve_contravariance() {
        for (actual, expected, valid) in [
            ("Scalar", "string", true),
            ("string", "Scalar", false),
            ("Scalar", "string|number", true),
            ("string|number", "Scalar", true),
            ("boolean", "Scalar", false),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            ws.def(r#"---@alias Scalar string|number"#);
            let crate::LuaType::DocFunction(actual_fn) = ws.ty(&format!("fun(value: {actual})"))
            else {
                panic!("function type");
            };
            let crate::LuaType::DocFunction(expected_fn) =
                ws.ty(&format!("fun(value: {expected})"))
            else {
                panic!("function type");
            };
            let file = ws.def("");
            let model = ws.analysis.semantic_model(file);
            let result = crate::semantic_model::infer::function_solver::functions_compatible(
                &model,
                &actual_fn,
                &expected_fn,
                &Default::default(),
            );
            expect_that!(result, eq(valid), "{actual} -> {expected}");
        }
    }

    #[gtest]
    fn callback_return_unions_and_cycles() {
        for (actual, expected, valid) in [
            ("Scalar", "string|number", true),
            ("string|number", "Scalar", true),
            ("Scalar?", "Scalar", false),
            ("Scalar", "Scalar?", true),
            ("string|boolean", "Scalar", false),
            ("Cycle", "string", false),
            ("string", "Cycle", false),
            ("string", "Recursive", true),
            ("boolean", "Recursive", false),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            ws.def(
                r#"
                ---@alias Scalar string|number
                ---@alias Cycle Cycle
                ---@alias Recursive Recursive|string
            "#,
            );
            let crate::LuaType::DocFunction(actual_fn) = ws.ty(&format!("fun():{actual}")) else {
                panic!("function type");
            };
            let crate::LuaType::DocFunction(expected_fn) = ws.ty(&format!("fun():{expected}"))
            else {
                panic!("function type");
            };
            let file = ws.def("");
            let model = ws.analysis.semantic_model(file);
            let result = crate::semantic_model::infer::function_solver::functions_compatible(
                &model,
                &actual_fn,
                &expected_fn,
                &Default::default(),
            );
            expect_that!(result, eq(valid), "{actual} -> {expected}");
        }
    }

    #[gtest]
    fn tuple_tails_check_every_present_element() {
        for (value, valid) in [
            ("{'head'}", true),
            ("{'head', 1, 2, 3}", true),
            ("{}", false),
            ("{1}", false),
            ("{'head', 'bad'}", false),
            ("{'head', 1, 2, 'bad'}", false),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            let code = format!(
                r#"
                ---@param callback fun():[string, number...]
                local function use(callback) end
                use(function() return {value} end)
            "#
            );
            expect_that!(
                ws.has_no_diagnostic(DiagnosticCode::ParamTypeMismatch, &code),
                eq(valid),
                "{value}"
            );
        }
    }
}

#[test]
fn test_builtin_length_argument_type() {
    use crate::check::test::check_source;
    use crate::{DiagnosticCode, VirtualWorkspace};
    let check_source = |source: &str| {
        check_source(source)
            .into_iter()
            .filter(|diagnostic| diagnostic.code == DiagnosticCode::ParamTypeMismatch)
            .collect::<Vec<_>>()
    };
    let prelude = r#"
        ---@class Train
        ---@class Metrics
        local Metrics = {}
        ---@param key string
        ---@param value integer
        function Metrics:set(key, value) end
        ---@type Train[]
        local selected_trains = {}
        ---@param value integer
        local function integer_value(value) end
        ---@param value Train[]
        local function train_values(value) end
        ---@param value string
        local function string_value(value) end
    "#;
    for expression in [
        "Metrics:set('match_count', #selected_trains)",
        "integer_value(#selected_trains)",
        "integer_value(#{})",
        "integer_value(#'train')",
    ] {
        let mut ws = VirtualWorkspace::new();
        assert!(
            ws.has_no_diagnostic(
                DiagnosticCode::ParamTypeMismatch,
                &format!("{prelude}\n{expression}"),
            ),
            "{expression}"
        );
    }
    for expression in [
        "Metrics:set('match_count', selected_trains)",
        "train_values(#selected_trains)",
        "string_value(#'train')",
    ] {
        let diagnostics = check_source(&format!("{prelude}\n{expression}"));
        assert_eq!(
            diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
            vec![DiagnosticCode::ParamTypeMismatch],
            "{expression}: {diagnostics:#?}"
        );
    }
}

#[test]
fn test_length_argument_preserves_operator_overload() {
    use crate::check::test::check_source;
    use crate::{DiagnosticCode, VirtualWorkspace};
    let check_source = |source: &str| {
        check_source(source)
            .into_iter()
            .filter(|diagnostic| diagnostic.code == DiagnosticCode::ParamTypeMismatch)
            .collect::<Vec<_>>()
    };
    let prelude = r#"
        ---@class Collection
        ---@operator len: string
        local Collection = {}
        ---@type Collection
        local values
        ---@param value string
        local function string_value(value) end
        ---@param value integer
        local function integer_value(value) end
    "#;
    let mut ws = VirtualWorkspace::new();
    assert!(ws.has_no_diagnostic(
        DiagnosticCode::ParamTypeMismatch,
        &format!("{prelude}\nstring_value(#values)"),
    ));
    let diagnostics = check_source(&format!("{prelude}\ninteger_value(#values)"));
    assert_eq!(
        diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
        vec![DiagnosticCode::ParamTypeMismatch],
        "{diagnostics:#?}"
    );
}

#[test]
fn test_length_argument_preserves_nullable_member_diagnostic() {
    use crate::DiagnosticCode;
    use crate::check::test::{check_source, count_by_code};
    let diagnostics = check_source(
        r#"
        ---@class Container
        ---@field values string[]
        ---@param value integer
        local function integer_value(value) return value end
        ---@param container Container?
        function length(container)
            integer_value(#container.values)
        end
    "#,
    );
    assert_eq!(
        count_by_code(&diagnostics, DiagnosticCode::NeedCheckNil),
        1,
        "{diagnostics:#?}"
    );
    assert_eq!(
        count_by_code(&diagnostics, DiagnosticCode::ParamTypeMismatch),
        0,
        "{diagnostics:#?}"
    );
}

#[cfg(test)]
mod class_index_array_compatibility {
    use crate::check::test::check_source;
    use crate::{DiagnosticCode, VirtualWorkspace};

    fn call_source(declaration: &str, source: &str, target: &str) -> String {
        format!(
            r#"
            {declaration}
            ---@param value {target}[]
            local function accept(value) return value end
            ---@type {source}
            local value
            accept(value)
        "#
        )
    }

    fn mismatch_count(declaration: &str, source: &str, target: &str) -> usize {
        check_source(&call_source(declaration, source, target))
            .into_iter()
            .filter(|d| d.code == DiagnosticCode::ParamTypeMismatch)
            .count()
    }

    #[test]
    fn class_array_results_preserve_callback_parameter_compatibility() {
        use crate::{LuaType, VariadicType};
        use std::rc::Rc;

        for (callback, expected) in [
            ("fun(): boolean", true),
            ("fun(value: boolean): boolean", false),
            ("fun(): string", false),
        ] {
            for source in [
                "CallbackList".to_string(),
                format!("GenericList<{callback}>"),
            ] {
                let mut ws = VirtualWorkspace::new();
                ws.def(&format!(
                    r#"
                    ---@class CallbackList
                    ---@field [integer] {callback}
                    local list = {{}}
                    ---@class GenericList<T>
                    ---@field [integer] T
                    local generic_list = {{}}
                "#
                ));
                let source_type = ws.ty(&source);
                let target = ws.ty("(fun(value: string): boolean)[]");
                for repeat in [false, true] {
                    let sequence = |typ| {
                        LuaType::Variadic(Rc::new(if repeat {
                            VariadicType::Repeat(typ)
                        } else {
                            VariadicType::Base(typ)
                        }))
                    };
                    assert_eq!(
                        ws.check_type(&sequence(target.clone()), &sequence(source_type.clone())),
                        expected,
                        "{source}: {callback}, repeat={repeat}"
                    );
                }
            }
        }
    }

    #[test]
    fn named_numeric_index_signature_is_an_array() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            &call_source(
                r#"
            ---@class StringList
            ---@field [integer] string
            ---@field data any
            local list = {}
        "#,
                "StringList",
                "string"
            ),
        ));
    }

    #[test]
    fn numeric_signatures_support_inheritance_aliases_and_generics() {
        for (declaration, source, target) in [
            (
                r#"
                ---@class NumberKeys
                ---@field [number] string
                local list = {}
            "#,
                "NumberKeys",
                "string",
            ),
            (
                r#"
                ---@class BaseList
                ---@field [integer] string
                local base = {}
                ---@class DerivedList: BaseList
                ---@field metadata boolean
                local derived = {}
                ---@alias ListAlias DerivedList
            "#,
                "ListAlias",
                "string",
            ),
            (
                r#"
                ---@class GenericList<T>
                ---@field [integer] T
                local list = {}
            "#,
                "GenericList<string>",
                "string",
            ),
            (
                r#"
                ---@class OptionalList
                ---@field [integer] string?
                local list = {}
            "#,
                "OptionalList",
                "(string?)",
            ),
            (
                r#"
                ---@class IntegerList
                ---@field [integer] integer
                local list = {}
            "#,
                "IntegerList",
                "number",
            ),
        ] {
            let mut ws = VirtualWorkspace::new();
            assert!(
                ws.has_no_diagnostic(
                    DiagnosticCode::ParamTypeMismatch,
                    &call_source(declaration, source, target),
                ),
                "{source} -> {target}[]"
            );
        }
    }

    #[test]
    fn incompatible_or_absent_signatures_are_rejected() {
        for (field, operator) in [
            ("[integer] number", ""),
            ("[integer] string?", ""),
            ("[string] string", ""),
            ("[1] string", ""),
            ("[\"integer\"] string", ""),
            ("data string", "---@operator len: integer"),
        ] {
            let declaration = format!(
                r#"
                ---@class NotAStringArray
                ---@field {field}
                {operator}
                local list = {{}}
            "#
            );
            assert_eq!(
                mismatch_count(&declaration, "NotAStringArray", "string"),
                1,
                "{field}"
            );
        }
        let generic = r#"
            ---@class GenericList<T>
            ---@field [integer] T
            local list = {}
        "#;
        assert_eq!(mismatch_count(generic, "GenericList<number>", "string"), 1);
    }

    #[test]
    fn specific_and_derived_signatures_take_precedence() {
        for fields in [
            "---@field [integer] string\n---@field [number] boolean",
            "---@field [number] boolean\n---@field [integer] string",
        ] {
            let specific = format!("---@class Indexed\n{fields}\nlocal list = {{}}");
            let mut ws = VirtualWorkspace::new();
            assert!(ws.has_no_diagnostic(
                DiagnosticCode::ParamTypeMismatch,
                &call_source(&specific, "Indexed", "string"),
            ));
            assert_eq!(mismatch_count(&specific, "Indexed", "boolean"), 1);
        }
        let inherited = r#"
            ---@class ParentList
            ---@field [integer] string
            local parent = {}
            ---@class ChildList: ParentList
            ---@field [integer] number
            local child = {}
        "#;
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            &call_source(inherited, "ChildList", "number"),
        ));
        assert_eq!(mismatch_count(inherited, "ChildList", "string"), 1);
    }

    #[test]
    fn numeric_array_projection_keeps_cross_file_defaults_and_aliases() {
        for (source, target, compatible) in [
            ("IndexModels.DefaultItems", "string", true),
            ("IndexModels.DefaultItems", "number", false),
            ("IndexModels.NumericItems", "number", true),
            ("IndexModels.NumericItems", "string", false),
            ("IndexModels.Derived<boolean>", "boolean", true),
            ("IndexModels.Derived<boolean>", "string", false),
        ] {
            let mut ws = VirtualWorkspace::new();
            ws.def_file(
                "index_models.lua",
                r#"
---@namespace IndexModels
---@class Items<T = string>
---@field [integer] T
local Items = {}
---@class Derived<T = string>: Items<T>
---@field integer boolean
local Derived = {}
---@alias DefaultItems Derived
---@alias NumericItems Derived<number>
"#,
            );
            assert_eq!(
                ws.has_no_diagnostic(
                    DiagnosticCode::ParamTypeMismatch,
                    &call_source("", source, target)
                ),
                compatible,
                "{source} -> {target}[]"
            );
        }
    }

    #[test]
    fn numeric_key_domains_require_full_array_coverage() {
        for (domain, compatible) in [
            ("integer", true),
            ("number", true),
            ("1", false),
            ("1|2", false),
            ("string", false),
        ] {
            let declarations = format!(
                "---@alias Key {domain}\n---@class IndexedByAlias\n---@field [Key] string\nlocal list = {{}}"
            );
            assert_eq!(
                mismatch_count(&declarations, "IndexedByAlias", "string"),
                usize::from(!compatible),
                "key domain={domain}"
            );
        }
    }

    #[test]
    fn generic_array_checks_keep_builtin_table_value_contract() {
        for with_std in [false, true] {
            let mut ws = if with_std {
                VirtualWorkspace::new_with_init_std_lib()
            } else {
                VirtualWorkspace::new()
            };
            let actual = ws.ty("table<integer,string>");
            let accepted = ws.ty("string[]");
            let rejected = ws.ty("number[]");
            assert!(ws.check_type(&accepted, &actual));
            assert!(!ws.check_type(&rejected, &actual));
        }
    }

    #[test]
    fn user_declared_table_generics_use_their_own_index_contract() {
        for (params, field, source, target, compatible) in [
            ("T", "[integer] T", "table<string>", "string[]", true),
            ("T", "[integer] T", "table<string>", "number[]", false),
            ("T", "[string] T", "table<string>", "string[]", false),
            (
                "K,V",
                "[integer] K",
                "table<string,number>",
                "string[]",
                true,
            ),
            (
                "K,V",
                "[integer] K",
                "table<string,number>",
                "number[]",
                false,
            ),
        ] {
            for (name, modifier, with_std) in [
                ("table", "", false),
                ("Table", "", false),
                ("Table", "", true),
                ("Custom.table", "", false),
                ("Custom.table", "", true),
                ("table", "(internal) ", false),
                ("table", "(internal) ", true),
            ] {
                let mut ws = if with_std {
                    VirtualWorkspace::new_with_init_std_lib()
                } else {
                    VirtualWorkspace::new()
                };
                ws.def(&format!(
                    "---@class {modifier}{name}<{params}>\n---@field {field}\nlocal CustomTable = {{}}"
                ));
                let source = source.replace("table", name);
                let actual = ws.ty(&source);
                let expected = ws.ty(target);
                assert_eq!(
                    ws.check_type(&expected, &actual),
                    compatible,
                    "{modifier}{source} -> {target}, field={field}, std={with_std}"
                );
            }
        }
    }
}

#[test]
fn constructor_nullable_field_contracts() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    for field in [
        "elements table<string, integer>?",
        "elements? table<string, integer>",
        "elements OptionalElements",
        "elements Optional<table<string, integer>>",
        "elements integer|nil",
        "elements any",
        "elements unknown",
        "elements Identity<unknown>",
    ] {
        let mut ws = VirtualWorkspace::new();
        assert!(
            ws.has_no_diagnostic(
                DiagnosticCode::ParamTypeMismatch,
                &format!(
                    r#"
            ---@alias OptionalElements table<string, integer>?
            ---@alias Optional<T> T|nil
            ---@alias Identity<T> T
            ---@class Options
            ---@field kind string
            ---@field {field}
            local Options = {{}}
            ---@param options Options
            local function create(options) end
            create {{kind = "test"}}
        "#
                )
            ),
            "{field}"
        );
    }
}

#[test]
fn constructor_required_field_contract_still_checked() {
    use crate::DiagnosticCode;
    use crate::check::test::{check_source, count_by_code};
    for field_type in ["Elements", "string", "UnresolvedElements"] {
        let diagnostics = check_source(&format!(
            r#"
        ---@alias Elements table<string, integer>
        ---@class Options
        ---@field kind string
        ---@field elements {field_type}
        local Options = {{}}
        ---@param options Options
        local function create(options) end
        create {{kind = "test"}}
    "#
        ));
        assert_eq!(
            count_by_code(&diagnostics, DiagnosticCode::MissingFields),
            1,
            "missing required {field_type} field must be diagnosed: {diagnostics:?}",
        );
    }
}

#[test]
fn test_nullable_union_projection_argument_contracts() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    for (target, present, expected_ok) in [
        ("integer?", "integer", true),
        ("any", "integer", true),
        ("integer", "integer", false),
        ("integer?", "string", false),
    ] {
        for receiver in [
            "ProjectionPresent|ProjectionAbsent",
            "ProjectionAlias",
            "ProjectionGeneric<ProjectionPresent>",
        ] {
            for argument in ["event.player_index", "(event.player_index)", "copy"] {
                let source = format!(
                    r#"
                ---@class ProjectionPresent
                ---@field player_index {present}
                local Present = {{}}
                ---@class ProjectionAbsent
                local Absent = {{}}
                ---@param index {target}
                local function accept(index) end
                ---@alias ProjectionAlias ProjectionPresent|ProjectionAbsent
                ---@alias ProjectionGeneric<T> T|ProjectionAbsent
                ---@param event {receiver}
                local function handler(event)
                    local copy = event.player_index
                    accept({argument})
                end
            "#
                );
                let mut ws = VirtualWorkspace::new();
                assert_eq!(
                    ws.has_no_diagnostic(DiagnosticCode::ParamTypeMismatch, &source),
                    expected_ok,
                    "{source}"
                );
            }
        }
    }
}

#[test]
fn test_nullable_union_projection_preserves_guarded_member() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    let source = r#"
        ---@class ProjectionGuardPresent
        ---@field player_index integer
        local Present = {}
        ---@class ProjectionGuardAbsent
        local Absent = {}
        ---@param index integer
        local function accept(index) end
        ---@param event ProjectionGuardPresent|ProjectionGuardAbsent
        local function handler(event)
            if event.player_index then accept(event.player_index) end
        end
    "#;
    let mut ws = VirtualWorkspace::new();
    assert!(ws.has_no_diagnostic(DiagnosticCode::ParamTypeMismatch, source));
    assert!(ws.has_no_diagnostic(DiagnosticCode::UnnecessaryIf, source));
}

#[test]
fn test_nullable_union_projection_retains_integer_and_nil_in_type() {
    use crate::{LuaType, VirtualWorkspace};
    use emmylua_parser::{LuaAstNode, LuaIndexExpr};
    let mut ws = VirtualWorkspace::new();
    let file = ws.def(
        r#"
        ---@class ProjectionTypePresent
        ---@field player_index integer
        local Present = {}
        ---@class ProjectionTypeAbsent
        local Absent = {}
        ---@param event ProjectionTypePresent|ProjectionTypeAbsent
        local function handler(event) return event.player_index end
    "#,
    );
    let model = ws.analysis.semantic_model(file);
    let index = model
        .chunk()
        .unwrap()
        .descendants::<LuaIndexExpr>()
        .next()
        .unwrap();
    assert_eq!(
        model.type_of_expr_at(index.get_syntax_id(), index.get_position()),
        LuaType::from_vec(vec![LuaType::Integer, LuaType::Nil])
    );
}

#[test]
fn test_nullable_union_projection_named_aliases() {
    use crate::{DiagnosticCode, LuaType, VirtualWorkspace};
    use emmylua_parser::{LuaAstNode, LuaIndexExpr};
    for annotation in [
        "ProjectionEvent",
        "ProjectionGeneric<ProjectionAliasPresent>",
    ] {
        let source = format!(
            r#"
        ---@class ProjectionAliasPresent
        ---@field player_index integer
        local Present = {{}}
        ---@class ProjectionAliasAbsent
        local Absent = {{}}
        ---@alias ProjectionEvent ProjectionAliasPresent|ProjectionAliasAbsent
        ---@alias ProjectionGeneric<T> T|ProjectionAliasAbsent
        ---@param value integer
        local function accept(value) end
        ---@param event {annotation}
        local function handler(event) accept(event.player_index) end
        "#
        );
        let mut ws = VirtualWorkspace::new();
        let accepts = ws.has_no_diagnostic(DiagnosticCode::ParamTypeMismatch, &source);
        let file = ws.def(&source);
        let model = ws.analysis.semantic_model(file);
        let index = model
            .chunk()
            .unwrap()
            .descendants::<LuaIndexExpr>()
            .next()
            .unwrap();
        assert_eq!(
            model.type_of_expr_at(index.get_syntax_id(), index.get_position()),
            LuaType::from_vec(vec![LuaType::Integer, LuaType::Nil]),
            "{annotation}"
        );
        assert!(!accepts, "{annotation}");
    }
}

#[test]
fn test_optional_alias_parameter_preserves_generic_binding() {
    let source = r#"
    ---@class Box<T>
    ---@field value T
    ---@generic T
    ---@param box Box<T>?
    ---@param other T
    local function accept(box, other) end
    ---@param box Box<string>?
    local function test(box)
        accept--[[@<string>]](box, 'valid')
        accept--[[@<string>]](box, 42)
    end
    "#;
    let mismatches: Vec<_> = super::check_source(source)
        .into_iter()
        .filter(|d| d.code == crate::DiagnosticCode::ParamTypeMismatch)
        .collect();
    assert_eq!(mismatches.len(), 1, "{mismatches:#?}");
}

#[test]
fn test_optional_alias_parameters_keep_valid_and_invalid_alternatives() {
    for (parameter, argument, expected) in [
        ("Filter?", "string?", 0),
        ("Filter?", "nil", 0),
        ("Filter?", "string|{name:string}|nil", 0),
        ("Filter?", "boolean?", 1),
        ("Filter?", "string|integer|nil", 1),
        ("Filter", "string?", 1),
        ("Filter", "nil", 1),
        ("string?", "integer?", 1),
        ("string?", "string|integer|nil", 1),
        ("Filter?", "MaybeString", 0),
    ] {
        let source = format!(
            r#"
        ---@alias Filter string|{{name:string}}
        ---@alias MaybeString string|nil
        ---@param item {parameter}
        local function accept(item) end
        ---@param item {argument}
        local function test(item) accept(item) end
        "#
        );
        if expected == 0 {
            let mut ws = crate::VirtualWorkspace::new();
            assert!(
                ws.has_no_diagnostic(crate::DiagnosticCode::ParamTypeMismatch, &source),
                "{parameter} <- {argument}"
            );
            continue;
        }
        let mismatches: Vec<_> = super::check_source(&source)
            .into_iter()
            .filter(|d| d.code == crate::DiagnosticCode::ParamTypeMismatch)
            .collect();
        assert_eq!(
            mismatches.len(),
            expected,
            "{parameter} <- {argument}: {mismatches:#?}"
        );
    }
}

#[test]
fn test_optional_union_alias_parameter_accepts_nullable_string() {
    let source = r#"
    ---@alias Filter string|{name:string}
    ---@class Train
    local Train = {
        ---@param item? Filter
        ---@return integer
        get_count = function(item) end
    }
    ---@param train Train
    ---@param item string?
    local function test(train, item)
        train.get_count(item)
    end
    "#;
    let mut ws = crate::VirtualWorkspace::new();
    assert!(ws.has_no_diagnostic(crate::DiagnosticCode::ParamTypeMismatch, source));
}

#[cfg(test)]
mod combined_localised_constructor_tests {
    use crate::DiagnosticCode;
    use crate::check::test::check_source;

    #[test]
    fn union_constructor_checks_respect_assertions_and_other_arguments() {
        let definitions = r#"
            ---@class Unit
            ---@field active boolean
            local Unit = {}
            ---@alias Message [string, Message...]|{x:number,y:number}|Unit|string|number|boolean
            ---@param message Message
            ---@param count integer
            local function emit(message, count) end
            ---@type string?
            local maybe
        "#;
        for (call, expected) in [
            ("emit({'hello', {'nested', 3}, true}, 1)", 0),
            ("emit({'hello', maybe} --[[@as Message]], 1)", 0),
            ("emit({'hello', maybe} --[[@as Message]], 'bad')", 1),
        ] {
            let diagnostics: Vec<_> = check_source(&format!("{definitions}\n{call}"))
                .into_iter()
                .filter(|d| {
                    matches!(
                        d.code,
                        DiagnosticCode::ParamTypeMismatch
                            | DiagnosticCode::AssignTypeMismatch
                            | DiagnosticCode::InjectField
                            | DiagnosticCode::MissingFields
                    )
                })
                .collect();
            assert_eq!(diagnostics.len(), expected, "{call}: {diagnostics:#?}");
            if expected == 1 {
                assert_eq!(diagnostics[0].code, DiagnosticCode::ParamTypeMismatch);
                assert!(diagnostics[0].message.contains("integer"));
            }
        }
        let invalid = check_source(&format!("{definitions}\nemit({{false}}, 1)"));
        assert!(
            invalid
                .iter()
                .any(|d| d.code == DiagnosticCode::InjectField)
                && invalid
                    .iter()
                    .any(|d| d.code == DiagnosticCode::MissingFields),
            "{invalid:?}"
        );
    }
}

#[test]
fn negative_integer_table_keys_keep_their_values() {
    use crate::DiagnosticCode::ParamTypeMismatch;
    use crate::check::test::check_source;

    let source = r#"
        ---@enum Codes
        local codes = {
            [-1] = 'ready', [-0.0] = 'idle', [(1)] = 42, [-(3)] = 'done',
            [-4.0] = 'four', [-(-5)] = 'five', [-6.5] = 'fraction',
            [-0x8000000000000000] = 'minimum',
        }
        local state = { code = -1 }
        ---@param text string
        local function display(text) end
        display(codes[state.code])
        display(codes[-1])
        display(codes[0])
        display(codes[-3])
        display(codes[-4])
        display(codes[5])
        display(codes[0x8000000000000000])
        display(codes[1])
        display(codes[-6])
        display(codes[-2])
        ---@param n integer
        local function number(n) end
        number(codes[-1])
        number(codes[state.code])
    "#;
    let mismatches: Vec<_> = check_source(source)
        .into_iter()
        .filter(|d| d.code == ParamTypeMismatch)
        .map(|d| &source[std::ops::Range::<usize>::from(d.range)])
        .collect();
    assert_eq!(
        mismatches,
        [
            "codes[1]",
            "codes[-6]",
            "codes[-2]",
            "codes[-1]",
            "codes[state.code]"
        ]
    );
}

#[test]
fn negative_integer_table_keys_do_not_alias_unsigned_literals() {
    use crate::check::test::check_source_with_emmyrc;
    use crate::config::EmmyrcLuaVersion;
    use crate::{DiagnosticCode, Emmyrc};

    for key in [
        "18446744073709551615ULL",
        "(18446744073709551615ULL)",
        "-1ULL",
        "-(1ull)",
        "-1LL",
        "1LL",
        "1ULL",
    ] {
        let mut config = Emmyrc::default();
        config.runtime.version = EmmyrcLuaVersion::LuaJIT;
        let source = format!(
            r#"
            ---@enum Codes
            local codes = {{ [{key}] = 42, [-1] = 'ready', [1] = 'one' }}
            ---@param text string
            local function display(text) print(text) end
            display(codes[-1])
            display(codes[1])
            ---@param n integer
            local function number(n) print(n) end
            number(codes[-1])
            number(codes[1])
            display(codes[1LL])
            "#
        );
        let diagnostics = check_source_with_emmyrc(&source, config);
        assert!(
            !diagnostics
                .iter()
                .any(|d| d.code == DiagnosticCode::SyntaxError),
            "{key}: {diagnostics:?}"
        );
        let mismatches: Vec<_> = diagnostics
            .iter()
            .filter(|d| d.code == DiagnosticCode::ParamTypeMismatch)
            .map(|d| usize::from(d.range.start()))
            .collect();
        // Only the two integer calls should fail. Unknown values would pass both.
        let expected = ["number(codes[-1])", "number(codes[1])"]
            .map(|call| source.find(call).unwrap() + "number(".len());
        assert_eq!(mismatches, expected, "{key}: {diagnostics:?}");
    }
}

#[test]
fn negative_integer_table_keys_preserve_map_reads_and_writes() {
    use crate::DiagnosticCode;
    use crate::check::test::check_source;

    let source = r#"
        ---@param values table<integer, string>
        ---@param text string
        local function put(values, text)
            values[-1] = text
            ---@type string
            local read = values[-1]
            ---@type integer
            local wrong = values[-1]
            return read, wrong
        end
        return put
    "#;
    let diagnostics = check_source(source);
    let errors: Vec<_> = diagnostics
        .iter()
        .filter(|d| {
            matches!(
                d.code,
                DiagnosticCode::AssignTypeMismatch
                    | DiagnosticCode::UndefinedField
                    | DiagnosticCode::InjectField
            )
        })
        .map(|d| (d.code, usize::from(d.range.start())))
        .collect();
    let wrong_read = source.rfind("values[-1]").unwrap();
    assert_eq!(
        errors,
        [(DiagnosticCode::AssignTypeMismatch, wrong_read)],
        "{diagnostics:?}"
    );
}

#[test]
fn negative_integer_table_keys_do_not_select_sequence_positions() {
    use crate::{LuaType, VirtualWorkspace};

    let mut ws = VirtualWorkspace::new();
    ws.def(
        r#"
        ---@type [string, number]
        pair = {"x", 3}
        ---@type string[]
        array = {"ok"}
        "#,
    );
    assert!(matches!(ws.expr_ty("pair"), LuaType::Tuple(_)));
    assert_eq!(ws.expr_ty("pair[-1]"), LuaType::Unknown);
    assert_eq!(ws.expr_ty("pair[0x8000000000000000]"), LuaType::Unknown);
    assert_eq!(ws.expr_ty("array[-1]"), ws.ty("string?"));
}

#[test]
fn negative_integer_table_keys_support_later_assignments() {
    use crate::DiagnosticCode::{AssignTypeMismatch, InjectField, UndefinedField};
    use crate::check::test::check_source;

    let source = r#"
        local t = {}
        t[-1] = 'negative'
        ---@type string
        local read = t[-1]
        ---@type integer
        local wrong = t[-1]
        return read, wrong
    "#;
    let diagnostics = check_source(source);
    let errors: Vec<_> = diagnostics
        .iter()
        .filter(|d| matches!(d.code, AssignTypeMismatch | InjectField | UndefinedField))
        .map(|d| (d.code, usize::from(d.range.start())))
        .collect();
    let wrong_read = source.rfind("t[-1]").unwrap();
    assert_eq!(
        errors,
        [(AssignTypeMismatch, wrong_read)],
        "{diagnostics:?}"
    );
}
