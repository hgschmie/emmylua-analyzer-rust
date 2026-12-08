#[cfg(test)]
mod test {
    use crate::DiagnosticCode;
    use crate::VirtualWorkspace;

    #[test]
    fn test_feat_724() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::PreferredLocalAlias,
            r#"
            local gsub = string.gsub
            print(string.gsub("hello", "l", "0"))
            "#,
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::PreferredLocalAlias,
            r#"
            local t = {
                a = ""
            }
            local h = t.a
            t.a = 'h'
            print(t.a)
            "#,
        ));
    }

    #[test]
    fn preferred_alias_requires_a_stable_local_binding() {
        for (body, expect_hint) in [
            ("speed = 4; print(t.speed)", false),
            ("print(t.speed); speed = 4", false),
            ("if flag then speed = 4 end; print(t.speed)", false),
            (
                "local function set() speed = 4 end; set(); print(t.speed)",
                false,
            ),
            ("for i = 1, 3 do print(t.speed); speed = i end", false),
            ("do local speed = 0; speed = 4 end; print(t.speed)", true),
            ("do local speed = 0; print(t.speed) end", false),
            ("do print(t.speed) end", true),
            ("print(t.speed)", true),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            let source = format!("local t = {{ speed = 1 }}\nlocal speed = t.speed\n{body}");
            assert_eq!(
                !ws.has_no_diagnostic(DiagnosticCode::PreferredLocalAlias, &source),
                expect_hint,
                "{body}"
            );
        }
    }

    #[test]
    fn field_read_before_alias_declaration_is_not_suggested() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::PreferredLocalAlias,
            "local t = { speed = 1 }; print(t.speed); local speed = t.speed",
        ));
    }
}
