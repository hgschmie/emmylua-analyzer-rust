#[cfg(test)]
mod test {
    use crate::DiagnosticCode;
    use crate::VirtualWorkspace;

    #[test]
    fn preferred_alias_requires_an_unchanged_receiver() {
        for (body, expect_hint) in [
            ("box.direction = 1", false),
            ("other.direction, box.direction = 1, 2", false),
            ("if rotate then box.direction = 1 end", false),
            ("box['direction'] = 1", false),
            ("box[key] = 1", false),
            ("(box).direction = 1", false),
            ("local ref = box; ref.width = 1", false),
            ("box = other", false),
            // Two instances can share the same member declaration.
            ("other.width = 1", false),
            ("other.direction = 1", true),
            ("do local box = other; box.direction = 1 end", true),
            ("box.direction = 1; local current = box.width", true),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            let source = format!(
                r#"
                ---@class Box
                ---@field width number
                ---@field direction number

                ---@param box Box
                ---@param other Box
                local function rotate_box(box, other, rotate, key)
                    local before = box.width;
                    {body}
                    return before, box.width
                end
                "#,
            );
            assert_eq!(
                !ws.has_no_diagnostic(DiagnosticCode::PreferredLocalAlias, &source),
                expect_hint,
                "{body}"
            );
        }
    }

    #[test]
    fn chained_reads_are_not_alias_candidates() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::PreferredLocalAlias,
            r#"
            local obj = { box = { width = 2, direction = 0 } }
            local before = obj.box.width
            print(obj.box.width)
            obj.box.direction = 1
            print(before, obj.box.width)
            "#,
        ));
    }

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
