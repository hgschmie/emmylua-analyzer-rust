#[cfg(test)]
mod test {
    use crate::{DiagnosticCode, ModuleVisibility, VirtualWorkspace};

    #[test]
    fn test_module_annotation() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        ws.def_files(vec![(
            "a.lua",
            r#"
                local a = {
                }
                return a
                "#,
        )]);

        ws.def(
            r#"
            ---@module "a"
            aaa = {}
            "#,
        );

        let aaa_ty = ws.expr_ty("aaa");
        assert!(aaa_ty.is_module_ref());
    }

    #[test]
    fn test_module_no_require() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        // ---@meta no-require has the highest priority
        let file_id = ws.def_file(
            "a.lua",
            r#"
                ---@meta no-require

                ---@public
                A = {
                }

                return A
                "#,
        );
        let module = ws.analysis.db.module_info_of(file_id);
        assert!(module.is_some());
        assert!(module.as_ref().unwrap().visible.is_hidden());
    }

    #[test]
    fn test_module_default_visibility() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        let file_id = ws.def_file(
            "a.lua",
            r#"
                A = {
                }

                return A
                "#,
        );
        let module = ws.analysis.db.module_info_of(file_id);
        assert!(module.is_some());
        assert!(module.as_ref().unwrap().visible == ModuleVisibility::Public);
    }

    #[test]
    fn test_module_internal() {
        let mut ws = VirtualWorkspace::new();
        {
            let file_id = ws.def_file(
                "a.lua",
                r#"
                ---@internal
                A = {
                }

                return A
                "#,
            );
            let module = ws.analysis.db.module_info_of(file_id);
            assert!(module.is_some());
            assert!(module.as_ref().unwrap().visible == ModuleVisibility::Internal);
        }
        {
            // Visibility must be attached to the definition statement
            let file_id = ws.def_file(
                "b.lua",
                r#"
                B = {
                }

                ---@internal
                return B
                "#,
            );
            let module = ws.analysis.db.module_info_of(file_id);
            assert!(module.is_some());
            assert!(module.as_ref().unwrap().visible == ModuleVisibility::Public);
        }

        {
            // When return returns an anonymous structure, visibility may be attached to it
            let file_id = ws.def_file(
                "c.lua",
                r#"

                ---@internal
                return {
                }
                "#,
            );
            let module = ws.analysis.db.module_info_of(file_id);
            assert!(module.is_some());
            assert!(module.as_ref().unwrap().visible == ModuleVisibility::Internal);
        }
    }

    #[test]
    fn module_return_exits_keep_optional_class_in_either_order() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_files(vec![
            (
                "early.lua",
                "if enabled then return nil end\n---@class Early\nlocal M = {}\nreturn M",
            ),
            (
                "late.lua",
                "---@class Late\nlocal M = {}\nif enabled then return M end\nreturn nil",
            ),
        ]);
        for (name, expected) in [("early", "Early?"), ("late", "Late?")] {
            assert_eq!(ws.expr_ty(&format!("require('{name}')")), ws.ty(expected));
        }
    }

    #[test]
    fn module_return_exits_follow_reachability_and_use_the_first_value() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_files(vec![
            (
                "choices.lua",
                r#"
                local function inner() return nil end
                if false then return nil end
                if flag then return 1, false else return 'ready', false end
            "#,
            ),
            ("stopped.lua", "while true do return 1 end\nreturn 'dead'"),
            ("empty.lua", "if enabled then return end\nreturn 1"),
            ("loop.lua", "for i = 1, n do return 1 end\nreturn 'done'"),
        ]);
        for (name, expected) in [
            ("choices", "integer|string"),
            ("stopped", "integer"),
            ("empty", "integer?"),
            ("loop", "integer|string"),
        ] {
            assert_eq!(
                ws.expr_ty(&format!("require('{name}')")),
                ws.ty(expected),
                "{name}"
            );
        }
    }

    #[test]
    fn module_return_exits_preserve_export_targets() {
        for (name, exits, expected) in [
            (
                "guard",
                "if enabled then return M end error('disabled')",
                "First",
            ),
            // Navigation uses the first syntactic target M. Type inference
            // can also resolve the standard error call and exclude M.
            (
                "dead",
                "if disabled then error('x'); return M end return N",
                "Second",
            ),
            ("exit", "if enabled then return M end os.exit(1)", "First"),
            ("implicit", "if enabled then return M end", "First"),
            (
                "optional",
                "if enabled then return nil end return M",
                "First?",
            ),
            ("same", "if enabled then return M end return M", "First"),
            (
                "distinct",
                "if enabled then return M end return N",
                "First|Second",
            ),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            let id = ws.def_file(
                &format!("{name}.lua"),
                &format!(
                    "---@class First\nlocal M = {{}}\n---@class Second\nlocal N = {{}}\n{exits}"
                ),
            );
            let model = ws.analysis.semantic_model(id);
            assert!(
                matches!(model.module_export(), Some(crate::ModuleExport::Decl { name, .. }) if name == "M")
            );
            assert_eq!(
                ws.expr_ty(&format!("require('{name}')")),
                ws.ty(expected),
                "{name}"
            );
        }
    }

    #[test]
    fn module_return_exits_skip_returns_after_standard_error() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_files(vec![
            ("early_error.lua", "if disabled then error('disabled'); return nil end return 1"),
            ("late_error.lua", "if enabled then return 1 end error('disabled'); return nil"),
            ("local_error.lua", "local function error(msg) end; if disabled then error('disabled'); return nil end return 1"),
            ("resolved.lua", "if enabled then return GlobalResult end return 's'"),
        ]);
        ws.def("GlobalResult = 1");
        for (name, expected) in [
            ("early_error", "integer"),
            ("late_error", "integer"),
            ("local_error", "integer?"),
            ("resolved", "integer|string"),
        ] {
            assert_eq!(
                ws.expr_ty(&format!("require('{name}')")),
                ws.ty(expected),
                "{name}"
            );
        }
    }

    #[test]
    fn module_return_exits_restore_the_only_reachable_factory_signature() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_file(
            "factory.lua",
            "if disabled then error('x'); return nil end return function(a) return 1 end",
        );
        assert_eq!(
            ws.expr_ty("require('factory')(42)"),
            crate::LuaType::Integer
        );
    }

    #[test]
    fn module_return_exits_global_error_override_and_nil_navigation() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_file("replacement.lua", "function error(message) end");
        ws.def_file(
            "guarded.lua",
            "if disabled then error('x'); return nil end return 1",
        );
        assert_eq!(ws.expr_ty("require('guarded')"), ws.ty("integer?"));
        let nil = ws.def_file("nil_only.lua", "return nil");
        let bare = ws.def_file("no_value.lua", "return");
        assert!(matches!(
            ws.analysis.semantic_model(nil).module_export(),
            Some(crate::ModuleExport::Expr { .. })
        ));
        assert!(matches!(
            ws.analysis.semantic_model(bare).module_export(),
            Some(crate::ModuleExport::None)
        ));
    }

    #[test]
    fn module_return_exits_do_not_replace_alternatives_with_one_factory() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_files(vec![
            (
                "maybe.lua",
                "if flag then return nil end return function(a) return 1 end",
            ),
            (
                "alt.lua",
                "if flag then return function() return 1 end end return 's'",
            ),
        ]);
        ws.def_file(
            "other_order.lua",
            "if flag then return function(a) return 1 end end return nil",
        );
        ws.def_file("sole.lua", "return function(a) return 1 end");
        let factory = ws.expr_ty("require('sole')");
        assert!(
            matches!(&factory, crate::LuaType::DocFunction(sig) if sig.get_params().len() == 1)
        );
        let expected = crate::LuaType::from_vec(vec![factory, crate::LuaType::Nil]);
        assert_eq!(ws.expr_ty("require('maybe')"), expected);
        assert_eq!(ws.expr_ty("require('other_order')"), expected);
        ws.def("local f = require('maybe'); if f then called = f(1) end");
        assert_eq!(ws.expr_ty("called"), crate::LuaType::Integer);
        let mixed = ws.expr_ty("require('alt')");
        assert!(matches!(&mixed, crate::LuaType::Union(parts)
            if parts.iter().any(|ty| ty.is_string()) && parts.iter().any(|ty| matches!(ty, crate::LuaType::DocFunction(_)))));
    }

    #[test]
    fn module_return_exits_merge_factories_without_losing_their_results() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_files(vec![
            (
                "same.lua",
                r#"
                if flag then return function(a) return 1 end end
                return function(a) return 2 end
            "#,
            ),
            (
                "other.lua",
                r#"
                if flag then return function(a) return 1 end end
                return function(b) return "ok" end
            "#,
            ),
            (
                "unresolved.lua",
                r#"
                if flag then return function(a) return 1 end end
                return require("missing")
            "#,
            ),
        ]);
        assert_eq!(ws.expr_ty("require('same')(42)"), crate::LuaType::Integer);
        assert_eq!(ws.expr_ty("require('other')(42)"), ws.ty("integer|string"));
        assert_eq!(ws.expr_ty("require('unresolved')"), crate::LuaType::Unknown);
    }

    #[test]
    fn module_return_exits_keep_later_method_definitions() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_file(
            "methods.lua",
            r#"
            local X = {}
            function X.foo() return 1 end
            local Y = {}
            function Y.foo() return 'ok' end
            if enabled then return X else return Y end
        "#,
        );
        ws.def_file("optional_method.lua", "local X = {}; function X.foo() return 1 end; local Y = {}; if enabled then return X else return Y end");
        let method = ws.expr_ty("require('optional_method').foo");
        // Match direct member lookup on the same union. Missing-member
        // nullability depends on how that lookup is configured.
        ws.def("---@class WithFoo\n---@field foo fun(): integer\n---@class WithoutFoo\n---@type WithFoo|WithoutFoo\nlocal obj\nmember_control = obj.foo");
        assert_eq!(method, ws.expr_ty("member_control"));
        let result = ws.expr_ty("require('methods').foo()");
        assert_eq!(result, ws.ty("integer|string"));
    }

    #[test]
    fn module_return_exits_keep_only_actual_local_types() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_files(vec![
            ("choice.lua","local N=1; if flag then return N end return 's'"),
            ("repeat_choice.lua","repeat if a then return 1 elseif b then return 's' end until done; return 1"),
            ("bare.lua", "return"),
            ("class_missing.lua", "---@class Known\nlocal M={}\nif enabled then return M end return require('missing')"),
        ]);
        for name in ["choice", "repeat_choice"] {
            assert_eq!(
                ws.expr_ty(&format!("require('{name}')")),
                ws.ty("integer|string"),
                "{name}"
            );
        }
        assert_eq!(ws.expr_ty("require('bare')"), crate::LuaType::Nil);
        assert_eq!(
            ws.expr_ty("require('class_missing')"),
            crate::LuaType::Unknown
        );
    }

    #[test]
    fn module_return_exits_table_and_literal_targets() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let id = ws.def_file(
            "tables.lua",
            "local X = {}; local Y = {}; if enabled then return X else return Y end",
        );
        assert!(
            matches!(ws.analysis.semantic_model(id).module_export(), Some(crate::ModuleExport::Decl { name, .. }) if name == "X")
        );
        let crate::LuaType::Union(alternatives) = ws.expr_ty("require('tables')") else {
            panic!("expected both table exports")
        };
        assert_eq!(alternatives.iter().count(), 2);
        assert_eq!(
            alternatives
                .iter()
                .filter(|ty| matches!(ty, crate::LuaType::TableConst(_)))
                .count(),
            2
        );
        let id = ws.def_file(
            "flag.lua",
            "local M = {}; if disabled then return false end return M",
        );
        assert!(matches!(
            ws.analysis.semantic_model(id).module_export(),
            Some(crate::ModuleExport::Expr { .. })
        ));
        let crate::LuaType::Union(choices) = ws.expr_ty("require('flag')") else {
            panic!("expected a boolean and a table");
        };
        assert!(choices.iter().any(|ty| ty.is_boolean()));
        assert!(
            choices
                .iter()
                .any(|ty| matches!(ty, crate::LuaType::TableConst(_)))
        );
        let id = ws.def_file("literal.lua", "if enabled then return 1 end return 1");
        assert!(matches!(
            ws.analysis.semantic_model(id).module_export(),
            Some(crate::ModuleExport::Expr { .. })
        ));
        assert_eq!(ws.expr_ty("require('literal')"), crate::LuaType::Integer);
    }

    #[test]
    fn module_return_exits_preserve_a_single_name_with_a_nil_guard() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_files(vec![
            ("guarded_global.lua", "if disabled then return end return MyGlobal"),
            ("guarded_local.lua", "local Unresolved = require('missing'); if disabled then return nil end return Unresolved"),
            ("only_nil.lua", "if disabled then return nil end return nil"),
        ]);
        for (name, expected) in [
            ("guarded_global", "MyGlobal?"),
            ("guarded_local", "Unresolved?"),
            ("only_nil", "nil"),
        ] {
            assert_eq!(
                ws.expr_ty(&format!("require('{name}')")),
                ws.ty(expected),
                "{name}"
            );
        }
    }

    #[test]
    fn module_return_exits_keep_unresolved_alternatives_unknown() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        for (name, exit) in [
            ("uncertain", "return require('missing')"),
            ("via_local", "local N = require('missing'); return N"),
            ("via_global", "return missing_global"),
        ] {
            ws.def_file(
                &format!("{name}.lua"),
                &format!("if enabled then return 1 end {exit}"),
            );
            assert_eq!(
                ws.expr_ty(&format!("require('{name}')")),
                crate::LuaType::Unknown,
                "{name}"
            );
        }
    }

    #[test]
    fn module_return_exits_use_only_first_call_result() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        for (name, prefix, expected) in [
            ("one_call", "", "integer"),
            ("two_exits", "if flag then return nil end", "integer?"),
        ] {
            ws.def_file(&format!("{name}.lua"), &format!("---@return integer, string\nlocal function f() return 1, 'extra' end\n{prefix}\nreturn f()"));
            assert_eq!(
                ws.expr_ty(&format!("require('{name}')")),
                ws.ty(expected),
                "{name}"
            );
        }
    }

    #[test]
    fn module_return_exits_stop_on_cyclic_require() {
        for order in [
            ["left", "right", "a_local", "b_local"],
            ["right", "left", "b_local", "a_local"],
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            ws.def_files(vec![
                (
                    "left.lua",
                    "if disabled then return nil end\nreturn require('right')",
                ),
                ("right.lua", "return require('left')"),
                (
                    "a_local.lua",
                    "if flag then return 1 end local R = require('b_local'); return R",
                ),
                ("b_local.lua", "return require('a_local')"),
                ("plain.lua", "return 1"),
            ]);
            for name in order {
                assert_eq!(
                    ws.expr_ty(&format!("require('{name}')")),
                    crate::LuaType::Unknown,
                    "{name}"
                );
            }
            assert_eq!(ws.expr_ty("require('plain')"), crate::LuaType::Integer);
        }
    }

    #[test]
    fn test_module_return_from_truthy_while_block() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        ws.def(
            r#"
                while {} do
                    return 1
                end
                "#,
        );

        // `def()` creates `virtual_0.lua`, so the block is requireable as `virtual_0`.
        let ty = ws.expr_ty(r#"require("virtual_0")"#);
        let integer = ws.ty("integer");
        assert_eq!(ty, integer);
    }

    // Migrated to semantic check/ (new pipeline); module export metadata block semantics pending semantic support.
    #[test]
    fn test_module_multiple_return_paths_preserve_export_metadata_block() {
        let mut ws = VirtualWorkspace::new();

        ws.def(
            r#"
                ---@class (partial) ModuleExport
                ---@field private hidden integer
                local export = {}

                if flag then
                    return export
                end

                return export
                "#,
        );

        // `AccessInvisible` only fires if the export still points at `export`.
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::AccessInvisible,
            r#"
                local export = require("virtual_0")
                export.hidden = 1
                "#,
        ));
    }
    #[test]
    fn test_require_inference_uses_source_root() {
        use emmylua_parser::{LuaAstToken, LuaLocalName};
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let base = ws.virtual_url_generator.base.clone();
        ws.analysis.add_main_workspace(base.join("a"));
        ws.analysis.add_main_workspace(base.join("b"));
        ws.def_files(vec![
            ("a/helper.lua", "return 11"),
            ("b/helper.lua", "return 'from-b'"),
        ]);
        for (path, expected) in [("a/control.lua", "integer"), ("b/control.lua", "string")] {
            let file = ws.def_file(path, "local value = require('helper')");
            let local = ws.get_node::<LuaLocalName>(file);
            let model = ws.analysis.semantic_model(file);
            let decl = model
                .decl_by_offset(local.get_name_token().unwrap().get_position())
                .unwrap();
            let typ = model.type_of_decl(&decl).unwrap();
            assert_eq!(ws.humanize_type(typ), expected);
        }
    }
}
