#[cfg(test)]
mod tests {
    use crate::{DiagnosticCode, VirtualWorkspace};

    use crate::Emmyrc;
    use crate::check::test::{check_source, check_source_with_emmyrc, count_by_code};

    #[test]
    fn test_undefined_global() {
        // `missing` is undefined; `print` is builtin, `x` is local, and `global_defined` is a workspace global, so none of those count.
        let diags = check_source(
            "local x = 1\nlocal y = missing\nprint(x)\nglobal_defined = 1\nlocal z = global_defined",
        );
        assert_eq!(count_by_code(&diags, DiagnosticCode::UndefinedGlobal), 1);
    }

    #[test]
    fn test_definition_position_not_undefined() {
        // Assignment target (definition site) is not undefined.
        let diags = check_source("foo = 1\nlocal y = foo");
        assert_eq!(count_by_code(&diags, DiagnosticCode::UndefinedGlobal), 0);
    }

    #[test]
    fn test_all_defined_ok() {
        let diags = check_source("local a = 1\nprint(a)");
        assert_eq!(count_by_code(&diags, DiagnosticCode::UndefinedGlobal), 0);
    }

    /// `emmyrc.diagnostics.globals` whitelist: configured global names are not reported.
    #[test]
    fn test_globals_config_whitelist() {
        let mut emmyrc = Emmyrc::default();
        emmyrc.diagnostics.globals.push("my_global".to_string());
        let diags = check_source_with_emmyrc("local a = my_global", emmyrc);
        assert_eq!(count_by_code(&diags, DiagnosticCode::UndefinedGlobal), 0);
    }

    #[test]
    fn test_cross_file_global_defined_via_g() {
        let mut ws = VirtualWorkspace::new();
        ws.def("_G.GetTime = function() end");
        assert!(ws.has_no_diagnostic(DiagnosticCode::UndefinedGlobal, "local t = GetTime()"));
    }

    #[test]
    fn test_cross_file_global_function_defined() {
        let mut ws = VirtualWorkspace::new();
        ws.def("function GetTime() end");
        assert!(ws.has_no_diagnostic(DiagnosticCode::UndefinedGlobal, "local t = GetTime()"));
    }

    /// `emmyrc.diagnostics.globals_regex`: names matching the regex are not reported.
    #[test]
    fn test_globals_regex_config_whitelist() {
        let mut emmyrc = Emmyrc::default();
        emmyrc
            .diagnostics
            .globals_regex
            .push("^m[0-9]+$".to_string());
        let diags = check_source_with_emmyrc("local a = m42\nlocal b = n42", emmyrc);
        // m42 matches the regex; n42 does not.
        assert_eq!(count_by_code(&diags, DiagnosticCode::UndefinedGlobal), 1);
    }

    #[test]
    fn for_variables_end_with_the_loop() {
        for header in ["for key = 1, 4 do", "for key, value in pairs({}) do"] {
            let code = format!(
                r#"
            {header}
                local function capture() return key end
                print(capture())
            end
            print(key)
            local function later() return key end
        "#
            );
            let diagnostics = check_source(&code);
            assert_eq!(
                count_by_code(&diagnostics, DiagnosticCode::UndefinedGlobal),
                2,
                "{header}"
            );
        }
    }

    #[test]
    fn for_variables_shadow_only_in_body() {
        let diagnostics = check_source(
            r#"
        local key = "outside"
        for key = 1, #key do
            ---@type integer
            local inside = key
        end
        ---@type string
        local after = key
        for first, second in pairs(second) do print(first, second) end
        print(second)
    "#,
        );
        assert_eq!(
            count_by_code(&diagnostics, DiagnosticCode::AssignTypeMismatch),
            0
        );
        assert_eq!(
            count_by_code(&diagnostics, DiagnosticCode::UndefinedGlobal),
            2
        );
    }

    #[test]
    fn for_variables_are_hidden_in_header_closures_and_empty_loops() {
        let diagnostics = check_source(
            r#"
            for i = 1, (function() return i end)() do end
            for k in (function() return k end)() do end
            local label = 'outside'
            for label = 1, 2 do
                for label in pairs({}) do print(label) end
                ---@type integer
                local restored = label
            end
            ---@type string
            local outer = label
        "#,
        );
        assert_eq!(
            count_by_code(&diagnostics, DiagnosticCode::UndefinedGlobal),
            2
        );
        assert_eq!(
            count_by_code(&diagnostics, DiagnosticCode::AssignTypeMismatch),
            0
        );
    }

    #[test]
    fn for_variables_are_absent_at_the_end_offset() {
        let mut ws = VirtualWorkspace::new();
        for source in [
            "for i = 1, 2 do print(i) end",
            "for i in f() do end",
            "for i = 1, i",
        ] {
            let file = ws.def(source);
            let model = ws.analysis.semantic_model(file);
            let facts = model.file_facts().unwrap();
            let decl = model.decl_by_offset(("for ".len() as u32).into()).unwrap();
            if let Some(read) = source.find("print(i)") {
                assert_eq!(
                    model.resolve_name(((read + "print(".len()) as u32).into()),
                    Some(decl)
                );
                assert!(
                    facts
                        .find_visible_decl_before_offset(
                            "i",
                            ((read + "print(".len()) as u32).into()
                        )
                        .is_some()
                );
            }
            assert!(
                facts
                    .find_visible_decl_before_offset("i", (source.len() as u32).into())
                    .is_none(),
                "{source}"
            );
        }
    }
}
