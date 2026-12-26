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
}
