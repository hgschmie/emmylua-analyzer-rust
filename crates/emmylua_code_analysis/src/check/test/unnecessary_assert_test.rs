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
}

#[test]
fn suppressed_missing_fields_do_not_make_assertions_impossible() {
    use crate::DiagnosticCode::{UndefinedField, UnnecessaryAssert};
    use crate::check::test::{check_source, count_by_code};

    let source = r#"
        local api = {}
        ---@enum Events
        api.events = { ready = 1 }
        ---@diagnostic disable-next-line: undefined-field
        assert(api.events.extension, "missing extension")
    "#;
    let diagnostics = check_source(source);
    assert_eq!(count_by_code(&diagnostics, UndefinedField), 0);
    assert_eq!(count_by_code(&diagnostics, UnnecessaryAssert), 0);

    let unsuppressed = source.replace("---@diagnostic disable-next-line: undefined-field", "");
    assert_eq!(
        count_by_code(&check_source(&unsuppressed), UnnecessaryAssert),
        1
    );
}

#[test]
fn suppressing_undefined_fields_preserves_known_assertions() {
    use crate::DiagnosticCode::UnnecessaryAssert;
    use crate::check::test::{check_source, count_by_code};

    for condition in [
        "false",
        "nil",
        "flags.off",
        "flags.empty",
        "flags.on",
        "false and flags.missing",
    ] {
        let diagnostics = check_source(&format!(
            r#"
            local flags = {{ off = false, empty = nil, on = true }}
            ---@diagnostic disable-next-line: undefined-field
            assert({condition})
            "#
        ));
        assert_eq!(
            count_by_code(&diagnostics, UnnecessaryAssert),
            1,
            "{condition}"
        );
    }
}
