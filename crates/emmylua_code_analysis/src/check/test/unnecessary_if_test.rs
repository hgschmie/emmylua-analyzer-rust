#[cfg(test)]
mod test {
    use crate::check;
    use crate::{DiagnosticCode, VirtualWorkspace};

    #[test]
    fn test_widened_generic_field_preserves_instance_type() {
        let mut ws = VirtualWorkspace::new();
        let source = r#"
            ---@class Box<T>
            ---@field value T
            ---@type Box<string>
            local box
            ---@cast box.value +?
            if box.value then
                inner = box.value
            end
            outer = box.value
        "#;
        assert!(ws.has_no_diagnostic(DiagnosticCode::UnnecessaryIf, source));
        assert_eq!(ws.expr_ty("inner"), ws.ty("string"));
        assert_eq!(ws.expr_ty("outer"), ws.ty("string?"));
    }

    #[test]
    fn test_widened_partial_generic_field_keeps_prior_guard() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@class Box<T>
            ---@field value T?
            ---@type Box<string>
            local box
            if box.value then
                ---@cast box.value +false
                result = box.value
            end
        "#,
        );
        assert_eq!(ws.expr_ty("result"), ws.ty("string|false"));
    }

    #[test]
    fn test_widened_inherited_generic_and_replacement_cast() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@class Base<T>
            ---@field value T?
            ---@class Derived<A, B> : Base<B>
            ---@type Derived<number, string>
            local box
            if box.value then
                ---@cast box.value +false
                inherited = box.value
            end
            ---@cast box.value number
            replaced = box.value
            ---@cast box.value +?, -?
            ordered = box.value
        "#,
        );
        assert_eq!(ws.expr_ty("inherited"), ws.ty("string|false"));
        assert_eq!(ws.expr_ty("replaced"), ws.ty("number"));
        assert_eq!(ws.expr_ty("ordered"), ws.ty("number"));
    }

    #[test]
    fn test_widened_generic_union_retains_false() {
        for field in ["T|number", "T?"] {
            let mut ws = VirtualWorkspace::new();
            ws.def(&format!(
                r#"
                ---@class Box<T>
                ---@field value {field}
                ---@type Box<string>
                local box
                ---@cast box.value +false
                result = box.value
            "#
            ));
            let expected = if field == "T?" {
                "string|nil|false"
            } else {
                "string|number|false"
            };
            assert_eq!(ws.expr_ty("result"), ws.ty(expected));
        }
    }

    #[test]
    fn test_widened_field_preserves_subclass_refinement() {
        for (cast, needs_guard) in [
            ("", false),
            ("---@cast obj.value +false", true),
            ("---@cast obj.value +?", true),
        ] {
            let mut ws = VirtualWorkspace::new();
            let source = format!(
                r#"
                ---@class Parent
                ---@field value string?
                ---@class Child : Parent
                ---@field value string
                ---@param obj Parent
                ---@param child Child
                local function test(obj, child)
                    obj = child
                    {cast}
                    if obj.value then print(obj.value) end
                end
            "#
            );
            assert_eq!(
                ws.has_no_diagnostic(DiagnosticCode::UnnecessaryIf, &source),
                needs_guard
            );
        }
    }

    #[test]
    fn test_widened_field_guard() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@class State
            ---@field entries {[string]: true}
            state = {}
            "#,
        );
        let guarded = r#"
            ---@cast state.entries +?
            if state.entries then
                state.entries['legacy'] = nil
            end
        "#;
        assert!(ws.has_no_diagnostic(DiagnosticCode::UnnecessaryIf, guarded));
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UnnecessaryIf,
            "---@cast state.entries +false\nif state.entries then end"
        ));
        assert!(ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, guarded));
        for cast in ["-?", "+string", "+?, -?", "+?\n---@cast state.entries -?"] {
            let source = format!(
                r#"
                ---@cast state.entries +?
                if state.entries then
                    ---@cast state.entries {cast}
                    state.entries['legacy'] = nil
                end
            "#
            );
            assert!(
                ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &source),
                "{cast}"
            );
        }
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            "---@cast state.entries +?\nstate.entries['legacy'] = nil"
        ));
        for cast in ["+?", "{[string]: true}?"] {
            let source = format!(
                r#"
                if state.entries then
                    ---@cast state.entries {cast}
                    state.entries['legacy'] = nil
                end
            "#
            );
            assert!(
                !ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &source),
                "{cast}"
            );
        }
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UnnecessaryIf,
            "if state.entries then state.entries['legacy'] = nil end"
        ));
    }

    #[test]
    fn test_vararg_unknown_and_boolean_conditions_are_not_constant() {
        let diagnostics = check::test::check_source(
            r#"
            local function unknown(...)
                if ... then print('present') end
                assert(...)
            end
            ---@param ... boolean
            local function boolean(...)
                if ... then print('true') end
                assert(...)
            end
            unknown(false)
            boolean(false)
        "#,
        );
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn test_vararg_false_conditions_still_report_impossible_branches() {
        let diagnostics = check::test::check_source(
            r#"
            ---@param ... false
            local function always_false(...)
                if ... then print('unreachable') end
                assert(...)
            end
            always_false(false)
        "#,
        );
        let messages: Vec<_> = diagnostics
            .iter()
            .map(|d| (d.code, d.message.as_str()))
            .collect();
        assert_eq!(
            messages,
            vec![
                (
                    DiagnosticCode::UnnecessaryAssert,
                    "Impossible assert: this expression is always falsy; prefer `error()`"
                ),
                (
                    DiagnosticCode::UnnecessaryIf,
                    "Impossible `if` statement: this condition is always falsy"
                ),
            ]
        );
    }

    #[test]
    fn test_issue_392() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(DiagnosticCode::UnnecessaryIf,
        r#"
        local a = false ---@type boolean|nil
        if a == nil or a then -- Unnecessary `if` statement: this condition is always truthy [unnecessary-if]
            print('a is not false')
        end
        "#
        ));
    }

    #[test]
    fn test_issue_396() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(DiagnosticCode::UnnecessaryIf,
        r#"
        local a = false ---@type 'a'|'b'
        if a ~= 'a' then -- Unnecessary `if` statement: this condition is always truthy [unnecessary-if]
        end
        "#
        ));
    }
}
