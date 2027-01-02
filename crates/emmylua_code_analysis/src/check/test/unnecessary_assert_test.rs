#[cfg(test)]
mod test {
    use crate::{DiagnosticCode, Emmyrc, VirtualWorkspace};

    #[test]
    fn test_1() {
        let mut ws = VirtualWorkspace::new();
        let mut config = Emmyrc::default();
        config.strict.array_index = true;
        ws.analysis.update_config(config.into());

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UnnecessaryAssert,
            r#"
            ---@type boolean
            local b
            assert(b)

            ---@type any
            local c
            assert(c)

            ---@type unknown
            local d
            assert(d)

            ---@type boolean
            local e
            assert(e)

            ---@type number?
            local f
            assert(f)

            ---@type integer[]
            local ints = {1, 2}
            assert(ints[3])

            ---@type [integer, integer]
            local enum = {1, 2}
            assert(enum[3])
        "#
        ));
    }

    #[test]
    fn test_2() {
        let mut ws = VirtualWorkspace::new();

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UnnecessaryAssert,
            r#"
            assert(true)
        "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UnnecessaryAssert,
            r#"
            ---@return integer
            local function hi()
              return 1
            end
            assert(hi(1))
            "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UnnecessaryAssert,
            r#"
            assert({}, 'hi')
            "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UnnecessaryAssert,
            r#"
            ---@type [integer, integer]
            local enum = {1, 2}
            assert(enum[2])
            "#
        ));
    }

    #[test]
    fn test_impossible_assert() {
        let mut ws = VirtualWorkspace::new();

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UnnecessaryAssert,
            r#"
            assert(false)
            "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UnnecessaryAssert,
            r#"
            assert(nil)
            "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UnnecessaryAssert,
            r#"
            assert(nil and 5)
            "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UnnecessaryAssert,
            r#"
            local a = false ---@type false
            assert(a)
            "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UnnecessaryAssert,
            r#"
            ---@type integer[]
            local a = {1,2,3}
            local b = a[2] ---@type integer|nil
            if not b then
              assert(b, "No second element!")
            end
            "#
        ));
    }

    #[test]
    fn suppressed_missing_fields_do_not_make_assertions_impossible() {
        use crate::check::test::{check_source, count_by_code};
        use DiagnosticCode::{UndefinedField, UnnecessaryAssert};

        let source = r#"
            local api = {}
            ---@enum Events
            api.events = { ready = 1 }
            ---@diagnostic disable-next-line: undefined-field
            assert((api.events.extension), "missing extension")
        "#;
        let diagnostics = check_source(source);
        assert_eq!(count_by_code(&diagnostics, UndefinedField), 0);
        assert_eq!(count_by_code(&diagnostics, UnnecessaryAssert), 0);
        // Reading through an absent parent can still index nil.
        let nested = check_source(&source.replace("events.extension", "events.extension.child"));
        assert_eq!(count_by_code(&nested, DiagnosticCode::NeedCheckNil), 1);
        assert_eq!(count_by_code(&nested, UnnecessaryAssert), 0);

        let unsuppressed = source.replace("---@diagnostic disable-next-line: undefined-field", "");
        assert_eq!(
            count_by_code(&check_source(&unsuppressed), UnnecessaryAssert),
            1
        );
    }

    #[test]
    fn suppressed_missing_class_field_can_be_provided_at_runtime() {
        use crate::check::test::{check_source, count_by_code};
        use DiagnosticCode::{UndefinedField, UnnecessaryAssert};

        let source = r#"
            ---@class Events
            ---@field ready integer

            ---@type Events
            local events
            ---@diagnostic disable-next-line: undefined-field
            assert(events.extra)
        "#;
        let baseline =
            check_source(&source.replace("---@diagnostic disable-next-line: undefined-field", ""));
        let suppressed = check_source(source);
        for code in [UndefinedField, UnnecessaryAssert] {
            assert_eq!(count_by_code(&baseline, code), 1);
            assert_eq!(count_by_code(&suppressed, code), 0);
        }
    }

    #[test]
    fn suppression_follows_the_missing_key_range() {
        use crate::check::test::{check_source, count_by_code};
        use DiagnosticCode::{UndefinedField, UnnecessaryAssert};

        let declaration = "---@enum Events\nlocal events = { ready = 1 }";
        let directive = "---@diagnostic disable-next-line: undefined-field";
        for call in [
            format!("{directive}\nassert(events[\"external\"])"),
            format!("assert(\n events\n {directive}\n .external\n)"),
        ] {
            let source = format!("{declaration}\n{call}");
            let baseline = check_source(&source.replace(directive, ""));
            assert_eq!(count_by_code(&baseline, UndefinedField), 1, "{call}");
            assert_eq!(count_by_code(&baseline, UnnecessaryAssert), 1, "{call}");
            let diagnostics = check_source(&source);
            assert_eq!(count_by_code(&diagnostics, UndefinedField), 0, "{call}");
            assert_eq!(count_by_code(&diagnostics, UnnecessaryAssert), 0, "{call}");
        }
        for call in [
            format!("{directive}\nassert(\n events.external)"),
            "---@diagnostic disable-next-line: undefined-global\nassert(events.external)".into(),
        ] {
            let diagnostics = check_source(&format!("{declaration}\n{call}"));
            assert_eq!(count_by_code(&diagnostics, UndefinedField), 1, "{call}");
            assert_eq!(count_by_code(&diagnostics, UnnecessaryAssert), 1, "{call}");
        }
    }

    #[test]
    fn only_explicit_field_suppressions_cover_impossible_assertions() {
        use crate::check::test::{check_source, check_source_with_emmyrc, count_by_code};
        use DiagnosticCode::{UndefinedField, UnnecessaryAssert};

        let source = "---@enum Events\nlocal events = { ready = 1 }\nassert(events.extra)";
        let baseline = check_source(source);
        assert_eq!(count_by_code(&baseline, UndefinedField), 1);
        assert_eq!(count_by_code(&baseline, UnnecessaryAssert), 1);
        let disabled = check_source(&format!(
            "---@diagnostic disable: undefined-field\n{source}"
        ));
        assert_eq!(count_by_code(&disabled, UndefinedField), 0);
        assert_eq!(count_by_code(&disabled, UnnecessaryAssert), 0);

        for directives in [
            "---@diagnostic disable: undefined-field\n---@diagnostic enable: undefined-field",
            "---@diagnostic enable: undefined-field\n---@diagnostic disable: undefined-field",
        ] {
            let enabled = check_source(&format!("{directives}\n{source}"));
            assert_eq!(count_by_code(&enabled, UndefinedField), 1, "{directives}");
            assert_eq!(
                count_by_code(&enabled, UnnecessaryAssert),
                1,
                "{directives}"
            );
        }

        let integer = check_source(
            "---@enum Events\nlocal events = { ready = 1 }\n---@diagnostic disable-next-line: undefined-field\nassert(events[8])",
        );
        assert_eq!(count_by_code(&integer, UndefinedField), 0);
        assert_eq!(count_by_code(&integer, UnnecessaryAssert), 1);

        let dynamic = check_source(
            r#"
            ---@enum Events
            local events = { ready = 1 }
            local key = "extra"
            ---@diagnostic disable-next-line: undefined-field
            assert(events[key])
            "#,
        );
        assert_eq!(count_by_code(&dynamic, UnnecessaryAssert), 1);

        let mut config = Emmyrc::default();
        config.diagnostics.disable.push(UndefinedField);
        let workspace = check_source_with_emmyrc(source, config);
        assert_eq!(count_by_code(&workspace, UndefinedField), 0);
        assert_eq!(count_by_code(&workspace, UnnecessaryAssert), 1);
    }

    #[test]
    fn suppressing_undefined_fields_preserves_known_assertions() {
        use crate::check::test::{check_source, count_by_code};

        for condition in [
            "false",
            "nil",
            "flags.off",
            "flags.empty",
            "flags.on",
            "false and flags.missing",
            "flags[key]",
            "items[1]",
            "obj.key",
            "indexed.key",
        ] {
            let diagnostics = check_source(&format!(
                r#"
                local flags = {{ off = false, empty = nil, on = true }}
                local key = "empty"
                ---@type nil[]
                local items
                ---@type {{ key: nil }}
                local obj
                ---@class Indexed
                ---@field [string] nil
                ---@type Indexed
                local indexed
                ---@diagnostic disable-next-line: undefined-field
                assert({condition})
                "#
            ));
            assert_eq!(
                count_by_code(&diagnostics, DiagnosticCode::UnnecessaryAssert),
                1,
                "{condition}"
            );
        }
    }
}
