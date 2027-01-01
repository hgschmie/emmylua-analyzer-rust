#[cfg(test)]
mod test {
    use emmylua_parser::{LuaAstNode, LuaIndexExpr};
    use lsp_types::NumberOrString;
    use tokio_util::sync::CancellationToken;

    use crate::check::test::{check_source, count_by_code};
    use crate::{DiagnosticCode, FileId, LuaType, VirtualWorkspace};

    #[test]
    fn guards_after_loops_follow_reachable_writes() {
        for (body, expected_warnings) in [
            ("for i = 1, limit do print(i) end", 0),
            ("for _, item in ipairs(items) do print(item) end", 0),
            (
                "for _, item in ipairs(items) do if item > 0 then break end end",
                0,
            ),
            ("for _, item in ipairs(items) do train = nil; break end", 1),
            (
                "for _, item in ipairs(items) do if item > 0 then train = nil end end",
                1,
            ),
            ("while false do train = nil end", 0),
            ("repeat print(train.id) until true", 0),
        ] {
            let diagnostics = check_source(&format!(
                r#"
                ---@class Train
                ---@field valid boolean
                ---@field id integer
                ---@param train Train?
                ---@param items integer[]
                ---@param limit integer
                local function visit(train, items, limit)
                    if not (train and train.valid) then return end
                    {body}
                    print(train.id)
                end
                "#,
            ));
            assert_eq!(
                count_by_code(&diagnostics, DiagnosticCode::NeedCheckNil),
                expected_warnings,
                "{body}: {diagnostics:#?}"
            );
        }
    }

    // 判空后的命名 cast 可以重新加入 nil, 成员投影不得再次使用旧 guard 将其移除.
    #[test]
    fn test_member_cast_restores_nil_after_guard() {
        for assignment in ["", "self.values = values"] {
            let diagnostics = check_source(&format!(
                r#"
                ---@class Holder
                ---@field values? table
                local M = {{}}
                ---@param values? table
                function M:read(values)
                    {assignment}
                    if not self.values then return end
                    ---@cast self.values +?
                    return self.values[1]
                end
                return M
                "#,
            ));
            assert_eq!(
                count_by_code(&diagnostics, DiagnosticCode::NeedCheckNil),
                1,
                "{assignment}: {diagnostics:#?}"
            );
        }
    }

    // 泛型字段最近写入的 nil 不能被接收者的声明类型覆盖.
    #[test]
    fn test_generic_member_write_preserves_nil() {
        let diagnostics = check_source(
            r#"
            ---@class Holder<T>
            ---@field value T
            local M = {}
            ---@param obj Holder<table>
            local function read(obj)
                ---@cast obj.value +?
                obj.value = nil
                return obj.value[1]
            end
            return M, read
            "#,
        );
        assert_eq!(
            count_by_code(&diagnostics, DiagnosticCode::NeedCheckNil),
            1,
            "{diagnostics:#?}"
        );
    }

    // 可选别名参与逻辑表达式时, 非空默认表应消除结果中的 nil.
    #[test]
    fn test_logical_alias_table_fallback_is_non_nil() {
        for (fallback, expected) in [("{}", 0), ("{ name = 'fallback' }", 0), ("nil", 1)] {
            let source = format!(
                r#"
                ---@param message table
                local function read(message)
                    local chat = type(message.chat) == 'table' and message.chat or nil
                    local sender = chat and chat.sender or {fallback}
                    return sender.name
                end
                return read
                "#,
            );
            let diagnostics = check_source(&source);
            assert_eq!(
                count_by_code(&diagnostics, DiagnosticCode::NeedCheckNil),
                expected,
                "{fallback}: {diagnostics:#?}"
            );
        }
    }

    // 当前方法的字段赋值应覆盖其他方法中的初始化, 同时保留当前方法的 nil 写入.
    #[test]
    fn test_member_assignment_uses_current_method_flow() {
        for (value, expected) in [("state", 0), ("nil", 1)] {
            let diagnostics = check_source(&format!(
                r#"
                ---@class State
                ---@field start fun(self: State)

                ---@class Holder
                ---@field state State
                local M = {{}}

                function M:init()
                    self.state = nil
                end

                ---@param state State
                function M:setup(state)
                    self.state = {value}
                    self.state:start()
                end
                return M
                "#,
            ));
            assert_eq!(
                count_by_code(&diagnostics, DiagnosticCode::NeedCheckNil),
                expected,
                "{value}: {diagnostics:#?}"
            );
        }
    }

    // 显式排除 nil 的行内 cast 应保护后续的成员访问.
    #[test]
    fn test_inline_cast_on_nullable_member_prefix() {
        let diagnostics = check_source(
            r#"
            ---@class Value
            ---@field read fun(self: Value, value: integer): integer

            ---@class Holder
            ---@field member? Value
            local Holder = {}

            function Holder:read()
                ---@diagnostic disable-next-line: undefined-field
                if not self.handle then
                    return
                end
                local value = self.member--[[@cast -?]]:read(1)
                self.member:read(2)
                return value
            end
            return Holder
            "#,
        );
        assert_eq!(
            count_by_code(&diagnostics, DiagnosticCode::NeedCheckNil),
            1,
            "{diagnostics:#?}"
        );
    }

    // 带类型标注的模块字典成员在动态索引时应保留值类型.
    #[test]
    fn test_annotated_member_dynamic_index() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let expected = ws.ty("table<string, { value: integer }>");
        let file_id = ws.def(
            r#"
            local M = {}
            ---@type table<string, { value: integer }>
            M.trees = {}

            ---@param name string
            function M.remove(name)
                if M.trees[name] then
                    return M.trees[name].value
                end
            end
            return M
            "#,
        );
        let model = ws.analysis.semantic_model(file_id);
        let index = model
            .chunk()
            .expect("chunk")
            .descendants::<LuaIndexExpr>()
            .find(|index| index.syntax().text() == "M.trees")
            .expect("dictionary member");
        let member = model
            .resolve_member(&index)
            .and_then(|resolved| resolved.member_id)
            .expect("member declaration");
        assert_eq!(model.type_of_member(&member), Some(expected));
        let diagnostics = ws
            .analysis
            .diagnose_file(file_id, CancellationToken::new())
            .expect("diagnostics");
        assert!(
            diagnostics.iter().all(|diagnostic| diagnostic.code
                != Some(NumberOrString::String(
                    DiagnosticCode::NeedCheckNil.get_name().to_string()
                ))),
            "{diagnostics:#?}"
        );
    }

    #[track_caller]
    fn assert_nil_checks(ws: &VirtualWorkspace, file_id: FileId, expected: usize) {
        let diagnostics = ws
            .analysis
            .diagnose_file(file_id, CancellationToken::new())
            .unwrap();
        let code = Some(NumberOrString::String(
            DiagnosticCode::NeedCheckNil.get_name().to_string(),
        ));
        let actual = diagnostics.iter().filter(|d| d.code == code).count();
        assert_eq!(actual, expected, "{diagnostics:#?}");
    }

    #[track_caller]
    fn assert_nil_checks_at(ws: &VirtualWorkspace, file_id: FileId, expected: &[&str]) {
        let model = ws.analysis.semantic_model(file_id);
        let document = model.document_current().expect("test document");
        let diagnostics = ws
            .analysis
            .diagnose_file(file_id, CancellationToken::new())
            .expect("diagnostics");
        let code = Some(NumberOrString::String(
            DiagnosticCode::NeedCheckNil.get_name().to_string(),
        ));
        let mut ranges = diagnostics
            .iter()
            .filter(|d| d.code == code)
            .map(|d| document.to_rowan_range(d.range).expect("diagnostic range"))
            .collect::<Vec<_>>();
        ranges.sort_by_key(|range| range.start());
        let actual = ranges
            .into_iter()
            .map(|range| document.get_text_slice(range))
            .collect::<Vec<_>>();
        assert_eq!(actual, expected, "{diagnostics:#?}");
    }

    #[test]
    fn test_pairs_only_yields_stored_values() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            ---@class Entry
            ---@field name string

            ---@param entries table<string, Entry?>
            ---@param key string
            local function read(entries, key)
                for _, entry in pairs(entries) do
                    visited = entry
                    print(entry.name)
                end

                local iterate = pairs
                for _, entry in iterate(entries) do
                    print(entry.name)
                end

                -- A lookup can still miss.
                print(entries[key].name)
            end
            "#,
        );
        assert_nil_checks_at(&ws, file_id, &["entries[key]"]);
        assert_eq!(ws.expr_ty("visited"), ws.ty("Entry"));
    }

    #[test]
    fn test_pairs_keeps_nil_from_custom_iterators() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            ---@return integer?, { name: string }?
            local function step(_, previous)
                if not previous then return 1, nil end
                return nil, nil
            end

            for _, direct in step do
                print(direct.name)
            end

            ---@return fun(t: table, previous: integer?): integer?, { name: string }?
            ---@return table
            ---@return nil
            local function pairs(t)
                return step, t, nil
            end
            for _, shadowed in pairs({}) do
                print(shadowed.name)
            end
            "#,
        );
        assert_nil_checks_at(&ws, file_id, &["direct", "shadowed"]);
    }

    #[test]
    fn test_shadowed_next_and_ipairs_use_their_own_iterators() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            ---@class Entries
            local mt = {}

            ---@return fun(): integer?, { name: string }
            function mt:__pairs() end

            ---@return fun(): integer?, { name: string }
            function mt:__ipairs() end

            ---@return integer?, { name: string }?
            local function step(_, previous)
                if not previous then return 1, nil end
                return nil, nil
            end

            ---@return fun(t: table, previous: integer?): integer?, { name: string }?
            ---@return table
            local function replacement(t)
                return step, t
            end

            local next = replacement
            local ipairs = replacement

            ---@param entries Entries
            local function read(entries)
                for _, by_next in next(entries) do
                    print(by_next.name)
                end
                for _, by_ipairs in ipairs(entries) do
                    print(by_ipairs.name)
                end
            end
            "#,
        );
        assert_nil_checks_at(&ws, file_id, &["by_next", "by_ipairs"]);
    }

    #[test]
    fn test_pairs_keeps_nil_from_metamethod() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            local mt = {}

            ---@return integer?, { name: string }?
            local function step(_, previous)
                if not previous then return 1, nil end
                return nil, nil
            end

            ---@return fun(t: table, previous: integer?): integer?, { name: string }?
            ---@return table
            ---@return nil
            function mt:__pairs()
                return step, self, nil
            end

            for _, entry in pairs(setmetatable({}, mt)) do
                print(entry.name)
            end

            ---@type table<integer, { name: string }?>
            local entries = {}
            for _, inline in pairs(setmetatable(entries, mt)) do
                print(inline.name)
            end

            ---@type table<integer, { name: string }?>
            local assigned = setmetatable({}, mt)
            for _, initialized in pairs(assigned) do
                print(initialized.name)
            end

            ---@type table<integer, { name: string }?>
            local changed = {}
            for _, before_attachment in pairs(changed) do
                print(before_attachment.name)
            end

            setmetatable(changed, mt)
            for _, attached in pairs(changed) do
                print(attached.name)
            end

            ---@param values table<integer, { name: string }?>
            ---@param unknown_mt table
            local function read(values, unknown_mt)
                local decorated = setmetatable(values, mt)
                for _, forwarded in pairs(decorated) do
                    print(forwarded.name)
                end

                for _, unknown in pairs(setmetatable(values, unknown_mt)) do
                    print(unknown.name)
                end
            end
            "#,
        );
        assert_nil_checks_at(
            &ws,
            file_id,
            &[
                "entry",
                "inline",
                "initialized",
                "attached",
                "forwarded",
                "unknown",
            ],
        );
    }

    #[test]
    fn test_pairs_uses_the_metatables_stored_fields() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            ---@class Entry
            ---@field name string

            local mt = setmetatable({}, {
                ---@return (fun(): (fun(): integer, Entry?))
                __index = function()
                    return function()
                        return function() return 1, nil end
                    end
                end,
            })

            ---@type table<integer, Entry>
            local entries = setmetatable({ { name = 'stored' } }, mt)
            for _, entry in pairs(entries) do
                print(entry.name)
            end
            "#,
        );
        assert_nil_checks_at(&ws, file_id, &[]);
    }

    #[test]
    fn test_pairs_metatable_follows_aliases_and_branches() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            ---@return integer?, { name: string }?
            local function step(_, previous)
                if not previous then return 1, nil end
                return nil, nil
            end

            local mt = {}
            ---@return fun(t: table, previous: integer?): integer?, { name: string }?
            ---@return table
            ---@return nil
            function mt:__pairs()
                return step, self, nil
            end

            ---@param flag boolean
            local function read(flag)
                ---@type table<integer, { name: string }>
                local entries = { { name = "stored" } }
                local alias = entries
                local attach = setmetatable
                if flag then
                    assert(attach(alias, mt))
                    for _, attached in pairs(entries) do print(attached.name) end
                else
                    for _, plain in pairs(entries) do print(plain.name) end
                end

                for _, merged in pairs(entries) do print(merged.name) end

                setmetatable(alias, nil)
                for _, cleared in pairs(entries) do print(cleared.name) end

                if attach(alias, mt) then
                    for _, conditioned in pairs(entries) do print(conditioned.name) end
                end
            end
            "#,
        );
        assert_nil_checks_at(&ws, file_id, &["attached", "merged", "conditioned"]);
    }

    #[test]
    fn test_dynamic_index_uses_metatable_value() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            r#"
            local options = setmetatable({}, {
                __index = function() return { text = 'hello' } end,
            })
            local throwing = setmetatable({}, {
                __index = function(_, key)
                    if key == 1 then return { text = 'hello' } end
                    error('missing key')
                end,
            })
            ---@param index integer
            ---@param key string
            local function read(index, key)
                print(throwing[index].text)
                print(options[index].text)
                print(options[key].text)
                integer_value = options[index]
                string_value = options[key]
            end
            "#,
        ));
        assert!(matches!(
            ws.expr_ty("integer_value"),
            LuaType::TableConst(_)
        ));
        assert!(matches!(ws.expr_ty("string_value"), LuaType::TableConst(_)));
    }

    #[test]
    fn test_dynamic_index_on_recursive_option_accessor() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            r#"
            ---@param get fun(key: string): any
            local function new_options(get)
                return setmetatable({}, {
                    __index = function(_, key)
                        if type(key) == 'number' then return new_options(get) end
                        return get(key)
                    end,
                })
            end
            ---@param get fun(key: string): any
            ---@param index integer
            local function read(get, index)
                local options = new_options(get)
                print(options[index].text)
            end
            "#,
        ));
    }

    #[test]
    fn test_dynamic_index_keeps_possible_nil() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            local options = setmetatable({}, {
                ---@return {text: string}?
                __index = function() return nil end,
            })
            local plain = { text = { text = 'hello' } }
            ---@param index integer
            ---@param key string
            local function read(index, key)
                print(options[index].text)
                print(options[key].text)
                print(plain[index].text)
                print(plain[key].text)
            end
            "#,
        );
        assert_nil_checks(&ws, file_id, 4);
    }

    #[test]
    fn test_dynamic_index_keeps_inferred_missing_returns() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            local empty = setmetatable({}, { __index = function() end })
            local conditional = setmetatable({}, {
                __index = function(_, key)
                    if key == 1 then return { text = 'hello' } end
                end,
            })
            local bare = setmetatable({}, { __index = function() return end })
            local partial = setmetatable({}, {
                __index = function(_, key)
                    if key == 1 then return end
                    return { text = 'hello' }
                end,
            })
            local raw = setmetatable({}, {
                __index = function(self, key) return rawget(self, key) end,
            })
            ---@param index integer
            ---@param key string
            local function read(index, key)
                print(empty[index].text)
                print(empty[key].text)
                print(conditional[index].text)
                print(conditional[key].text)
                print(bare[index].text)
                print(bare[key].text)
                print(partial[index].text)
                print(partial[key].text)
                print(raw[index].text)
                print(raw[key].text)
            end
            "#,
        );
        assert_nil_checks(&ws, file_id, 10);
    }

    #[test]
    fn test_dynamic_index_keeps_forwarded_missing_returns() {
        for body in [
            "",
            "if flag then return { text = 'hello' } end",
            "local function error() end; error()",
            "error = function() end; error()",
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            let source = format!(
                r#"
                ---@param flag boolean
                local function maybe(flag) {body} end
                local forward = maybe
                local options = setmetatable({{}}, {{
                    __index = function(_, key) return forward(key == 1) end,
                }})
                ---@param index integer
                ---@param key string
                local function read(index, key)
                    print(options[index].text)
                    print(options[key].text)
                end
                "#,
            );
            let file_id = ws.def(&source);
            assert_nil_checks(&ws, file_id, 2);
        }
    }

    #[test]
    fn test_dynamic_index_keeps_generic_callback_nil() {
        for (annotation, body, nil_checks) in [
            ("", "if flag then return { text = 'hello' } end", 2),
            (
                "---@return {text: string}?",
                "if flag then return { text = 'hello' } end",
                2,
            ),
            ("", "return { text = 'hello' }", 0),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            let source = format!(
                r#"
                ---@generic T
                ---@param f fun(flag: boolean): T
                ---@param flag boolean
                ---@return T
                local function call(f, flag) return f(flag) end
                ---@param flag boolean
                {annotation}
                local function value(flag) {body} end
                local options = setmetatable({{}}, {{
                    __index = function(_, key) return call(value, key == 1) end,
                }})
                ---@param index integer
                ---@param key string
                local function read(index, key)
                    print(options[index].text)
                    print(options[key].text)
                end
                "#,
            );
            let file_id = ws.def(&source);
            assert_nil_checks(&ws, file_id, nil_checks);
        }
    }

    #[test]
    fn test_dynamic_index_keeps_overloaded_generic_callback_nil() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            ---@generic T
            ---@param f fun(flag: boolean): T
            ---@param flag boolean
            ---@return T
            local function call(f, flag) return f(flag) end
            ---@param flag boolean
            local function maybe(flag)
                if flag then return { text = 'hello' } end
            end
            ---@overload fun(self: table, key: string): nil
            local function lookup(_, key) return call(maybe, key == 1) end
            local options = setmetatable({}, { __index = lookup })
            ---@param index integer
            ---@param key string
            local function read(index, key)
                print(options[index].text)
                print(options[key].text)
            end
            "#,
        );
        assert_nil_checks(&ws, file_id, 2);
    }

    #[test]
    fn test_dynamic_index_keeps_nil_after_later_error_replacement() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            r#"
            local function maybe(flag)
                if flag then return { text = 'hello' } end
                error('missing')
            end
            error = function() end
            local options = setmetatable({}, {
                __index = function(_, key) return maybe(key == 1) end,
            })
            ---@param index integer
            local function read(index) print(options[index].text) end
            "#,
        ));
    }

    #[test]
    fn test_dynamic_index_keeps_nil_after_large_integer_comparison() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            r#"
            local options = setmetatable({}, {
                __index = function()
                    if 9007199254740992 == 9007199254740993 then
                        return { text = 'hello' }
                    end
                end,
            })
            ---@param index integer
            local function read(index) print(options[index].text) end
            "#,
        ));
    }

    const CORRELATED_PICK: &str = r#"
            ---@param left boolean
            ---@param right boolean
            ---@return boolean, boolean, string?
            ---@return_overload true, true, string
            ---@return_overload true, false, nil
            ---@return_overload false, true, nil
            local function pick(left, right)
                if left and right then return true, true, 'hello' end
                if left then return true, false, nil end
                return false, true, nil
            end
    "#;

    #[test]
    fn test_correlated_guards_keep_nil_after_discriminant_write() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            &format!(
                r#"
            {CORRELATED_PICK}
            ---@param left boolean
            ---@param right boolean
            ---@param replace boolean
            local function read(left, right, replace)
                local a, b, value = pick(left, right)
                if replace then b = true end
                if a then
                    if b then print(value:upper()) end
                end
            end
            "#,
            ),
        ));
    }

    #[test]
    fn test_correlated_guards_keep_nil_after_captured_write() {
        for (body, call, nil_checks) in [
            ("b = true", "change()", 1),
            ("value = nil", "change()", 1),
            ("print(a)", "change()", 0),
            ("b = b", "change()", 0),
            ("b = true", "", 0),
            ("value = nil", "", 0),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            let file_id = ws.def(&format!(
                r#"
                {CORRELATED_PICK}
                ---@param left boolean
                ---@param right boolean
                local function read(left, right)
                    local a, b, value = pick(left, right)
                    local function change() {body} end
                    if a then
                        {call}
                        if b then print(value:upper()) end
                    end
                end
                "#,
            ));
            assert_nil_checks(&ws, file_id, nil_checks);
        }
    }

    #[test]
    fn test_correlated_guards_use_the_same_return_row() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(&format!(
            r#"
            {CORRELATED_PICK}
            ---@param left boolean
            ---@param right boolean
            local function read(left, right)
                local a, b, value = pick(left, right)
                if a then
                    if b then successful = value end
                    if not b then missing = value end
                end
            end
        "#,
        ));
        assert_eq!(ws.expr_ty("successful"), ws.ty("string"));
        assert_eq!(ws.expr_ty("missing"), ws.ty("nil"));
    }

    #[test]
    fn test_correlated_guards_keep_nil_after_write() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            ---@param flag boolean
            ---@return boolean, string?
            ---@return_overload true, string
            ---@return_overload false, nil
            local function pick(flag)
                if flag then return true, 'hello' end
                return false, nil
            end
            ---@param flag boolean
            ---@param replace boolean
            local function read(flag, replace)
                local ok, value = pick(flag)
                if ok then
                    success = value
                    print(value:upper())
                end
                if not ok then
                    failure = value
                    print(value:upper())
                end
                if replace then value = nil end
                if ok then
                    after_write = value
                    print(value:upper())
                end
            end
            "#,
        );
        assert_eq!(ws.expr_ty("success"), ws.ty("string"));
        assert_eq!(ws.expr_ty("failure"), ws.ty("nil"));
        assert_eq!(ws.expr_ty("after_write"), ws.ty("string?"));
        assert_nil_checks(&ws, file_id, 2);
    }

    #[test]
    fn test_guard_after_branch_assignment() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            ---@param value string?
            ---@param flag boolean
            local function read(value, flag)
                if flag then value = 'hello' end
                print(value and value:upper())
            end

            ---@param hash (integer|fun(): integer)?
            local function normalize(hash)
                if type(hash) == 'number' then
                    local number = hash
                    hash = function() return number end
                end
                print(hash and hash())
            end
            "#,
        );
        assert_nil_checks(&ws, file_id, 0);
    }

    #[test]
    fn test_type_guards_follow_the_builtin_function() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            ---@param aliased string?
            ---@param reassigned string?
            local function check_alias(aliased, reassigned)
                local classify = type
                if classify(aliased) == 'string' then aliased:upper() end

                local kind = classify(aliased)
                if kind == 'string' then aliased:upper() end

                local is_string = classify(aliased) == 'string'
                if is_string then aliased:upper() end

                classify = function(_) return 'string' end
                if classify(reassigned) == 'string' then reassigned:upper() end
            end

            local function type(_) return 'string' end

            ---@param shadowed string?
            local function check_shadowing(shadowed)
                if type(shadowed) == 'string' then shadowed:upper() end

                local kind = type(shadowed)
                if kind == 'string' then shadowed:upper() end

                local is_other = type(shadowed) ~= 'string'
                if is_other then return end
                shadowed:upper()
            end
            "#,
        );

        assert_nil_checks_at(
            &ws,
            file_id,
            &["reassigned", "shadowed", "shadowed", "shadowed"],
        );
    }

    #[test]
    fn test_saved_type_guards_keep_nil_after_writes() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            ---@param by_kind string?
            ---@param by_flag string?
            ---@param changed string?
            ---@param unchanged string?
            ---@param replacement string?
            local function read(by_kind, by_flag, changed, unchanged, replacement)
                local classify = type
                local kind = classify(by_kind)
                kind = 'string'
                if kind == 'string' then by_kind:upper() end

                local flag = classify(by_flag) == 'string'
                flag = true
                if flag then by_flag:upper() end

                local function replace() changed = replacement end
                local was_string = classify(changed) == 'string'
                replace()
                if was_string then changed:upper() end

                unchanged = replacement
                local saved_kind = classify(unchanged)
                classify = function(_) return 'number' end
                if saved_kind == 'string' then unchanged:upper() end
                unchanged = replacement
            end
            "#,
        );

        assert_nil_checks_at(&ws, file_id, &["by_kind", "by_flag", "changed"]);
    }

    #[test]
    fn test_saved_type_guard_keeps_correlated_nil_after_write() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            ---@param flag boolean
            ---@return string | integer, string?
            ---@return_overload string, string
            ---@return_overload integer, nil
            local function pick(flag)
                if flag then return 'tag', 'text' end
                return 1, nil
            end

            ---@param flag boolean
            local function read(flag)
                local classify = type
                local tag, result = pick(flag)
                local kind = classify(tag)
                kind = 'string'
                if kind == 'string' then result:upper() end
            end
            "#,
        );

        assert_nil_checks_at(&ws, file_id, &["result"]);
    }

    #[test]
    fn test_saved_type_guard_keeps_all_table_return_rows() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            ---@class GuardRecord
            ---@field name string

            ---@param table_row boolean
            ---@param record_row boolean
            ---@return table | GuardRecord | string, string?
            ---@return_overload table, string
            ---@return_overload GuardRecord, nil
            ---@return_overload string, string
            local function pick(table_row, record_row)
                if table_row then return {}, 'text' end
                if record_row then
                    ---@type GuardRecord
                    local tag = { name = 'name' }
                    return tag, nil
                end
                return 'tag', 'text'
            end

            ---@param table_row boolean
            ---@param record_row boolean
            local function read(table_row, record_row)
                local classify = type
                local tag, result = pick(table_row, record_row)
                local kind = classify(tag)
                if kind == 'table' then
                    table_result = result
                else
                    string_result = result
                end
            end
            "#,
        );

        assert_eq!(ws.expr_ty("table_result"), ws.ty("string?"));
        assert_eq!(ws.expr_ty("string_result"), ws.ty("string"));
    }

    #[test]
    fn test_saved_type_guard_tracks_loop_writes() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            ---@param refreshed string?
            ---@param stale string?
            ---@param after_loop string?
            ---@param run boolean
            local function read(refreshed, stale, after_loop, run)
                local classify = type
                local stale_kind = classify(stale)
                local before_loop = classify(after_loop)

                while run do
                    local fresh_kind = classify(refreshed)
                    if fresh_kind == 'string' then refreshed:upper() end
                    if stale_kind == 'string' then stale:upper() end
                    refreshed = nil
                    stale = nil
                    after_loop = nil
                end

                if before_loop == 'string' then after_loop:upper() end
            end
            "#,
        );

        assert_nil_checks_at(&ws, file_id, &["stale", "after_loop"]);
    }

    #[test]
    fn test_saved_type_guard_follows_loop_exits() {
        for header in [
            "while run do",
            "for _ = 1, count do",
            "for _ in pairs(entries) do",
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            let file_id = ws.def(&format!(
                r#"
                ---@param on_other_branch string?
                ---@param on_return string?
                ---@param on_break string?
                ---@param stop boolean
                ---@param run boolean
                ---@param count integer
                ---@param entries table
                local function read(on_other_branch, on_return, on_break, stop, run, count, entries)
                    local classify = type
                    local branch_kind = classify(on_other_branch)
                    if stop then
                        {header}
                            on_other_branch = nil
                            break
                        end
                        return
                    end
                    if branch_kind == 'string' then on_other_branch:upper() end

                    local return_kind = classify(on_return)
                    {header}
                        on_return = nil
                        return
                    end
                    if return_kind == 'string' then on_return:upper() end

                    local break_kind = classify(on_break)
                    {header}
                        on_break = nil
                        break
                    end
                    if break_kind == 'string' then on_break:upper() end
                end
                "#,
            ));

            assert_nil_checks_at(&ws, file_id, &["on_break"]);
        }
    }

    #[test]
    fn test_saved_type_guard_follows_loop_back_edges() {
        for (header, footer) in [
            ("for _ in pairs(entries) do", "end"),
            ("repeat", "until done"),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            let file_id = ws.def(&format!(
                r#"
                ---@param stale string?
                ---@param refreshed string?
                ---@param entries table
                ---@param done boolean
                local function read(stale, refreshed, entries, done)
                    local kind = type(stale)
                    {header}
                        if kind == 'string' then stale:upper() end
                        stale = nil
                    {footer}

                    {header}
                        local fresh_kind = type(refreshed)
                        if fresh_kind == 'string' then refreshed:upper() end
                        refreshed = nil
                    {footer}
                end
                "#,
            ));

            assert_nil_checks_at(&ws, file_id, &["stale"]);
        }
    }

    #[test]
    fn test_saved_type_guard_follows_goto_paths() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            ---@param forward string?
            ---@param indirect string?
            ---@param skipped string?
            ---@param run boolean
            local function read(forward, indirect, skipped, run)
                local forward_kind = type(forward)
                while run do
                    goto write
                    ::write::
                    forward = nil
                    break
                end
                if forward_kind == 'string' then forward:upper() end

                local indirect_kind = type(indirect)
                while run do
                    goto start
                    ::write::
                    indirect = nil
                    goto leave
                    ::start::
                    goto write
                    ::leave::
                    break
                end
                if indirect_kind == 'string' then indirect:upper() end

                local skipped_kind = type(skipped)
                while run do
                    goto leave
                    ::unused::
                    skipped = nil
                    ::leave::
                    break
                end
                if skipped_kind == 'string' then skipped:upper() end
            end
            "#,
        );

        assert_nil_checks_at(&ws, file_id, &["forward", "indirect"]);
    }

    #[test]
    fn test_saved_type_guard_ignores_writes_in_unused_local_function() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            ---@param value string?
            local function read(value)
                local kind = type(value)
                local function unused() value = nil end
                if kind == 'string' then value:upper() end
            end
            "#,
        );

        assert_nil_checks_at(&ws, file_id, &[]);
    }

    #[test]
    fn test_saved_nil_check_narrows_global() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            r#"
            ---@type string?
            value = nil

            local function read()
                local present = value ~= nil
                if present then value:upper() end
            end
            "#,
        ));
    }

    #[test]
    fn test_saved_type_guard_tracks_global_writes() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            ---@param optional string?
            ---@param run boolean
            local function read(optional, run)
                unchanged = optional
                local unchanged_kind = type(unchanged)
                if unchanged_kind == 'string' then unchanged:upper() end

                replaced = optional
                local old_kind = type(replaced)
                replaced = nil
                if old_kind == 'string' then replaced:upper() end

                through_environment = optional
                local classify = type
                local environment_kind = classify(through_environment)
                _G.through_environment = nil
                if environment_kind == 'string' then through_environment:upper() end

                loop_value = optional
                local before_loop = classify(loop_value)
                while run do loop_value = nil; break end
                if before_loop == 'string' then loop_value:upper() end
            end
            "#,
        );

        assert_nil_checks_at(
            &ws,
            file_id,
            &["replaced", "through_environment", "loop_value"],
        );
    }

    #[test]
    fn test_type_guard_comparison_operators() {
        for (operator, when_true, when_false) in [
            ("==", "string", "nil"),
            ("~=", "nil", "string"),
            ("<", "string?", "string?"),
            ("<=", "string?", "string?"),
            (">", "string?", "string?"),
            (">=", "string?", "string?"),
        ] {
            for (setup, left, right) in [
                ("", "type(value)", "'string'"),
                ("local classify = type", "('string')", "(classify(value))"),
                ("local kind = type(value)", "kind", "'string'"),
            ] {
                let mut ws = VirtualWorkspace::new_with_init_std_lib();
                ws.def(&format!(
                    r#"
                    ---@param value string?
                    local function compare(value)
                        {setup}
                        if {left} {operator} {right} then
                            on_true = value
                        else
                            on_false = value
                        end
                    end
                    "#,
                ));

                assert_eq!(
                    (ws.expr_ty("on_true"), ws.expr_ty("on_false")),
                    (ws.ty(when_true), ws.ty(when_false)),
                    "{left} {operator} {right}",
                );
            }
        }
    }

    #[test]
    fn test_guards_do_not_hide_nil_after_merge_or_write() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            ---@param value string?
            ---@param flag boolean
            local function read(value, flag)
                if flag then value = 'hello' end
                print(value and value:upper())
                print(value:upper())
                if value then
                    value = nil
                    print(value:upper())
                end
            end
            "#,
        );
        assert_nil_checks(&ws, file_id, 2);
    }

    fn check_class_array_guard(element_type: &str, body: &str, expected_codes: &[DiagnosticCode]) {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let mut emmyrc = ws.get_emmyrc();
        emmyrc.strict.array_index = true;
        ws.update_emmyrc(emmyrc);
        let file_id = ws.def(&format!(
            r#"
            ---@class Container
            ---@field items {element_type}[]
            local _Container = {{}}

            ---@param t Container
            ---@param _other Container
            ---@param _index integer
            local function read(t, _other, _index)
                {body}
            end
            read({{ items = {{ 'hello' }} }}, {{ items = {{}} }}, 1)
            "#,
        ));
        let diagnostics = ws
            .analysis
            .diagnose_file(file_id, CancellationToken::new())
            .expect("diagnostics");
        let expected = expected_codes
            .iter()
            .map(|code| Some(NumberOrString::String(code.get_name().to_string())))
            .collect::<Vec<_>>();
        assert_eq!(
            diagnostics
                .iter()
                .map(|d| d.code.clone())
                .collect::<Vec<_>>(),
            expected,
            "{body}: {diagnostics:#?}"
        );
    }

    #[test]
    fn test_class_array_element_guards() {
        for body in [
            "if t.items[1] then print(t.items[1]:sub(1)) end",
            "if not t.items[1] then return end; print(t.items[1]:sub(1))",
            "if t.items[1] ~= nil then print(t.items[1]:sub(1)) end",
            "if t.items[1] == nil then return end; print(t.items[1]:sub(1))",
            "if t.items[1] then t.items[2] = 'other'; print(t.items[1]:sub(1)) end",
            "t.items = {}; if t.items[1] then print(t.items[1]:sub(1)) end",
            "if t.items[1] then t.items[1] = t.items[1]:sub(1) end",
            "t.items[1] = t.items[2]; if t.items[1] then print(t.items[1]:sub(1)) end",
        ] {
            check_class_array_guard("string", body, &[]);
        }
    }

    #[test]
    fn test_class_array_element_guard_writes() {
        for body in [
            "if t.items[1] then t.items[1] = nil; print(t.items[1]:sub(1)) end",
            "if t.items[1] then t.items[1.0] = nil; print(t.items[1]:sub(1)) end",
            "if t.items[1] then t.items[1e0] = nil; print(t.items[1]:sub(1)) end",
            "if t.items[1] then t.items = {}; print(t.items[1]:sub(1)) end",
            "if t.items[1] then t = _other; print(t.items[1]:sub(1)) end",
            "if t.items[1] then t.items[_index] = nil; print(t.items[1]:sub(1)) end",
            "if t.items[1] then if _index == 1 then t.items = {} end; print(t.items[1]:sub(1)) end",
        ] {
            check_class_array_guard(
                "string",
                body,
                &[
                    DiagnosticCode::ParamTypeMismatch,
                    DiagnosticCode::NeedCheckNil,
                ],
            );
        }
    }

    #[test]
    fn test_class_array_element_guard_scope() {
        for body in [
            "print(t.items[1]:sub(1))",
            "if t.items[1] then print(t.items[2]:sub(1)) end",
            "if t.items[1] then end; print(t.items[1]:sub(1))",
            "if t.items[1] then print(_other.items[1]:sub(1)) end",
            "if t.items[1] then local function later() print(t.items[1]:sub(1)) end; t.items = {}; later() end",
            "if (t.items[1] ~= nil) ~= nil then print(t.items[1]:sub(1)) end",
            "if (not not t.items[1]) ~= nil then print(t.items[1]:sub(1)) end",
        ] {
            check_class_array_guard(
                "string",
                body,
                &[
                    DiagnosticCode::ParamTypeMismatch,
                    DiagnosticCode::NeedCheckNil,
                ],
            );
        }
        check_class_array_guard(
            "string",
            "if t.items[1] then local t = _other; print(t.items[1]:sub(1)) end",
            &[
                DiagnosticCode::RedefinedLocal,
                DiagnosticCode::ParamTypeMismatch,
                DiagnosticCode::NeedCheckNil,
            ],
        );
    }

    #[test]
    fn test_class_array_element_guard_preserves_assignment_type() {
        for (value, expected) in [
            ("'hello'", &[] as &[DiagnosticCode]),
            ("1", &[DiagnosticCode::AssignTypeMismatch]),
        ] {
            check_class_array_guard(
                "(string|number)",
                &format!(
                    r#"
                    t.items[1] = {value}
                    if t.items[1] then
                        ---@type string
                        local _s = t.items[1]
                    end
                    "#,
                ),
                expected,
            );
        }
    }

    #[test]
    fn test_issue_245() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            r#"
        local a --- @type table?
        local _ = (a and a.type == 'change') and a.field
        "#
        ));
    }
    #[test]
    fn test_issue_402() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            r#"
            ---@class A
            local a = {}

            ---@param self table?
            function a.new(self)
                if self then
                    self.a = 1
                end
            end
        "#
        ));
    }

    #[test]
    fn test_issue_474() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            r#"
            ---@class Range4
            ---@class TSNode: userdata
            ---@field range fun(self: TSNode): Range4

            ---@param node_or_range TSNode|Range4
            ---@return Range4
            function foo(node_or_range)
                if type(node_or_range) == 'table' then
                    return node_or_range
                else
                    return node_or_range:range()
                end
            end
            "#
        ));
    }

    #[test]
    fn test_cast() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@class Cast1
            ---@field get fun(self: self, a: number): Cast1?
            ---@field get2 fun(self: self, a: number): Cast1?
        "#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            r#"
                ---@type Cast1
                local A

                local a = A:get(1) --[[@cast -?]]
                    :get2(2)
            "#
        ));
    }

    #[test]
    fn test_issue_895_891() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            r#"
        local t = {
        123,
        234,
        345,
        }

        ---@param id number
        function test(id) end

        for i = 1, #t do
            test(t[i]) -- expected 'number' but found (123|234|345)?
        end
        "#,
        ));
    }

    #[test]
    fn test_issue_886() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::AssignTypeMismatch,
            r#"
        ---@type string[]
        local a = {}

        -- if #a == 0 then return end
        if not a[1] then return end

        -- ---@type string
        -- local s = a[1]

        ---@type string
        local s = a[#a]
        "#,
        ));
    }

    #[test]
    fn test_asserted_index_assignment_prefix_is_not_nil() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            r#"
        ---@type integer[][]
        local res
        res[1][1] = assert(res[1])[2]
        "#,
        ));
    }

    #[test]
    fn test_numeric_for_len_expr_narrows_loop_body_value_to_non_nil() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            r#"
        ---@type false|fun(...)[]?
        local calls

        -- `#calls` itself may raise; the body read is what this pins.
        ---@diagnostic disable-next-line: need-check-nil
        for i = 1, #calls do
            calls[i](...)
        end
        "#,
        ));
    }

    // `not` 守卫的 else 分支同样应去掉 nil, 不再要求判空.
    #[test]
    fn test_not_member_else_branch_narrows() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            r#"
        ---@class Fix01
        ---@field _main Fix01.T?
        local M = {}

        ---@class Fix01.T
        ---@field get fun(): boolean

        function M:bind()
            if not self._main then
                return true
            else
                local child = self._main:get()
                return child
            end
        end
        return M
        "#,
        ));
    }

    // `not` 的真分支把成员收窄为 nil, 其中的成员访问仍应判空.
    #[test]
    fn test_not_member_true_branch_narrows_to_nil() {
        let mut ws = VirtualWorkspace::new();
        let file = ws.def(
            r#"
        ---@class Fix01
        ---@field _main Fix01.T?
        local M = {}

        ---@class Fix01.T
        ---@field get fun(): boolean

        function M:bind()
            if not self._main then
                local child = self._main:get()
                return child
            end
        end
        return M
        "#,
        );
        let model = ws.analysis.semantic_model(file);
        let chunk = model.chunk().expect("chunk");
        let access = chunk
            .descendants::<LuaIndexExpr>()
            .filter(|index| index.syntax().text() == "self._main")
            .last()
            .expect("member access");
        assert_eq!(
            model.type_of_expr_at(access.get_syntax_id(), access.get_position()),
            LuaType::Nil
        );
    }

    // 运行时成员写入之后, `and` / `if` 守卫仍应把同一访问路径收窄为非空.
    #[test]
    fn test_runtime_member_write_then_guard_narrows() {
        for body in [
            "local aid = runtime.client and runtime.client.aid",
            "if runtime.client then local aid = runtime.client.aid end",
        ] {
            let mut ws = VirtualWorkspace::new();
            let source = format!(
                r#"
        ---@class Fix01.Client
        ---@field aid integer
        ---@class Fix01.Runtime
        ---@field client? Fix01.Client
        ---@type Fix01.Runtime
        local runtime = {{}}
        local M = {{}}
        runtime.client = runtime.client or nil
        function M.next_request_id()
            {body}
        end
        return M
        "#
            );
            assert!(
                ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &source),
                "{body}"
            );
        }
    }

    #[test]
    fn test_not_member_early_return_guard() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            r#"
        ---@class Fix01
        ---@field _main Fix01.T?
        local M = {}

        ---@class Fix01.T
        ---@field get fun(): boolean

        function M:bind()
            if not self._main then
                return
            end
            local child = self._main:get()
            return child
        end
        return M
        "#,
        ));
    }

    #[test]
    fn test_different_asserted_index_assignment_prefix_still_needs_nil_check() {
        let mut ws = VirtualWorkspace::new();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            r#"
        ---@type integer[][]
        local res
        res[1][1] = assert(res[2])[2]
        "#,
        ));
    }

    /// Arithmetic on nil raises, as indexing nil does. Each operand that may be nil is reported once.
    #[test]
    fn test_arithmetic_on_nullable_operand() {
        for (body, expected) in [
            ("return x - 1", 1),
            ("return 1 + x", 1),
            ("return x * x", 2),
            ("return x / 2, x // 2, x % 2, x ^ 2", 4),
            ("return -x", 1),
            // `#y` raises on nil, but a length is never nil: only `y` is reported.
            ("return #y + 1", 1),
            // A missing member is undefined-field's to report, its length too.
            ("return #b.missing + 1", 0),
            // Guarded, defaulted, or not nil at all.
            ("return x and x - 1", 0),
            ("if x then return x - 1 end", 0),
            ("return (x or 0) - 1", 0),
            ("return a + 1, -a", 0),
            ("local s = 0 for i = 1, #t do s = s + t[i] end return s", 0),
            // Neither concatenation nor bitwise operators are arithmetic here (0.25.1 did not check them).
            ("return x .. '', x & 1", 0),
            // An operand typed bare `nil` is an inference gap (a field of a `table` call result),
            // not a value that may be nil: left alone.
            ("return tb().x + 1", 0),
        ] {
            let source = format!(
                r#"
                ---@alias NcnInfo table

                ---@return NcnInfo
                local function tb() return {{}} end

                ---@class NcnBox
                local NcnBox = {{}}

                ---@param x integer?
                ---@param a any
                ---@param t integer[]
                ---@param y any?
                ---@param b NcnBox
                local function f(x, a, t, y, b)
                    {body}
                end
                return f
                "#
            );
            assert_eq!(
                count_by_code(&check_source(&source), DiagnosticCode::NeedCheckNil),
                expected,
                "{body}"
            );
        }
    }

    #[test]
    fn test_length_of_nullable_operand() {
        let mut ws = VirtualWorkspace::new();
        // `#nil` raises, as `nil.x` does.
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            r#"
            ---@param w string?
            local function f(w) return #w end
            return f
        "#
        ));
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            r#"
            ---@param w string?
            local function f(w) return w and #w end
            return f
        "#
        ));
        // Where it yields a value, the length is an integer, not the operand's `string?`.
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@param n integer
            local function take(n) end
            ---@param w string?
            local function f(w) take(#w) take(1 + #w - 1) end
            return f
        "#
        ));
    }

    fn nil_messages(source: &str) -> Vec<String> {
        check_source(source)
            .into_iter()
            .filter(|d| d.code == DiagnosticCode::NeedCheckNil)
            .map(|d| d.message)
            .collect()
    }

    /// A length is never nil, so arithmetic on it adds nothing: `#w - 1` reports `w`, not `#w`.
    #[test]
    fn test_arithmetic_on_length_reports_the_operand_once() {
        let source = r#"
            ---@param w string?
            local function f(w) return #w - 1 end
            return f
        "#;
        assert_eq!(nil_messages(source), vec!["w may be nil".to_string()]);
    }

    /// A call that may return nothing is a nilable arithmetic operand: its first result slot
    /// decides, as in the VM's operands. Read raw, `(integer?,integer?,string?...)` hid its nil
    /// (`s:find(..) + 1`), while the parenthesized `(s:find(..)) + 1` was reported.
    #[test]
    fn test_call_that_may_return_nothing_may_be_nil_as_an_operand() {
        let mut ws = VirtualWorkspace::new();
        let maybe = r#"
            local function g(x)
              if x then
                return 1
              end
            end
        "#;
        for use_ in ["print(g(1) + 1)", "print(-g(1))"] {
            assert!(
                !ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &format!("{maybe}\n{use_}")),
                "{use_}"
            );
        }
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            r#"
            local function h()
              return 1
            end
            print(h() + 1, -h())
            "#
        ));
        // A name keeps its flow type: a local from a result list, guarded, is not nil again
        // (blink.cmp `docs.lua`, reduced; projecting names reported both operands here).
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            r#"
            --- @param lines string[]
            --- @return number?, number?
            function docs.get_code_block_range(lines, row)
            end
            function docs.extract_detail_from_doc(detail, documentation)
              local doc_lines = docs.split_lines(documentation)
              local code_block_start, code_block_end = docs.get_code_block_range(doc_lines, detail_line)
              if code_block_start ~= nil and code_block_end ~= nil then
                detail_lines = vim.list_slice(doc_lines, code_block_start + 1, code_block_end - 1)
              end
            end
            function docs.split_lines(text)
            end
            "#
        ));
    }
}

#[test]
fn test_member_primitive_guards() {
    use crate::{DiagnosticCode, LuaType, VirtualWorkspace};
    use emmylua_parser::{LuaAstNode, LuaIndexExpr};
    for body in [
        "if type(elem.handler) == 'table' then local observed = elem.handler -- observe\n print(elem.handler.name) end",
        "if 'table' == type(elem.handler) then local observed = elem.handler -- observe\n print(observed.name) end",
        "if type(elem['handler']) ~= 'table' then return end; local observed = elem.handler -- observe\n print(observed.name)",
        "if not (type(elem.handler) ~= 'table') then local observed = elem.handler -- observe\n print(observed.name) end",
        "if type(elem.handler) == 'table' then else return end; local observed = elem.handler -- observe\n print(observed.name)",
        "if type(elem.handler) == 'string' then return end; if elem.handler ~= nil then local observed = elem.handler -- observe\n print(observed.name) end",
    ] {
        let source = format!(
            r#"
        ---@class PrimitiveHandler
        ---@field name string
        local Handler = {{}}
        ---@class PrimitiveElement
        ---@field handler PrimitiveHandler|string|nil
        local Element = {{}}
        ---@param elem PrimitiveElement
        local function read(elem) {body} end
        "#
        );
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(
            ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &source),
            "{body}"
        );
        let file = ws.def(&source);
        let model = ws.analysis.semantic_model(file);
        let marker = source.find("-- observe").unwrap();
        let pos = source[..marker].rfind("elem.handler").unwrap() as u32;
        let index = model
            .chunk()
            .unwrap()
            .descendants::<LuaIndexExpr>()
            .find(|i| {
                u32::from(i.get_position()) == pos
                    && i.get_range().len() == rowan::TextSize::from("elem.handler".len() as u32)
            })
            .unwrap();
        let ty = model.type_of_expr_at(index.get_syntax_id(), index.get_position());
        assert!(
            matches!(&ty, LuaType::Ref(id) if id.get_name() == "PrimitiveHandler"),
            "{body}: {ty:?}"
        );
    }
}

#[test]
fn test_member_primitive_guards_preserve_invalidations() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    for body in [
        "print(elem.handler.name)",
        "if type(other.handler) == 'table' then print(elem.handler.name) end",
        "if type(elem.handler) == 'table' then elem.handler = nil; print(elem.handler.name) end",
        "local type = function(_) return 'table' end; if type(elem.handler) == 'table' then print(elem.handler.name) end",
        "if type(elem.handler) == 'nil' then print(elem.handler.name) end",
    ] {
        let source = format!(
            r#"
        ---@class PrimitiveNegativeHandler
        ---@field name string
        local Handler = {{}}
        ---@class PrimitiveNegativeElement
        ---@field handler PrimitiveNegativeHandler?
        local Element = {{}}
        ---@param elem PrimitiveNegativeElement
        ---@param other PrimitiveNegativeElement
        local function read(elem, other) {body} end
        "#
        );
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(
            !ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &source),
            "{body}"
        );
    }
}

#[test]
fn test_member_primitive_guards_filter_other_primitives() {
    use crate::{DiagnosticCode, LuaType, VirtualWorkspace};
    use emmylua_parser::{LuaAstNode, LuaIndexExpr};
    for (guard, expected) in [
        ("type(elem.value) == 'string'", LuaType::String),
        ("'number' == type(elem.value)", LuaType::Integer),
        (
            "type(elem.value) ~= 'string' and type(elem.value) ~= 'nil'",
            LuaType::Integer,
        ),
    ] {
        let source = format!(
            r#"
        ---@class PrimitiveValues
        ---@field value string|integer|nil
        local Element = {{}}
        ---@param elem PrimitiveValues
        local function read(elem)
            if {guard} then local observed = elem.value end
        end
        "#
        );
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(
            ws.has_no_diagnostic(DiagnosticCode::UnnecessaryIf, &source),
            "{guard}"
        );
        let file = ws.def(&source);
        let model = ws.analysis.semantic_model(file);
        let index = model
            .chunk()
            .unwrap()
            .descendants::<LuaIndexExpr>()
            .last()
            .unwrap();
        assert_eq!(
            model.type_of_expr_at(index.get_syntax_id(), index.get_position()),
            expected,
            "{guard}"
        );
    }
}

#[test]
fn unguarded_numeric_runtime_member_keeps_assignment_precision() {
    use crate::{LuaType, VirtualWorkspace};
    use emmylua_parser::{LuaAstNode, LuaIndexExpr};
    for assignment in ["7", "7.5"] {
        let mut ws = VirtualWorkspace::new();
        let file = ws.def(&format!(
            r#"
---@class RuntimeNumericMember
---@field value number|string|nil
local Values = {{}}
---@param elem RuntimeNumericMember
local function read(elem)
    elem.value = {assignment}
    local observed = elem.value -- observe
end
"#
        ));
        let model = ws.analysis.semantic_model(file);
        let access = model
            .chunk()
            .unwrap()
            .descendants::<LuaIndexExpr>()
            .filter(|index| index.get_text() == "elem.value")
            .last()
            .unwrap();
        let expected = if assignment == "7" {
            LuaType::IntegerConst(7)
        } else {
            LuaType::FloatConst(7.5)
        };
        assert_eq!(
            model.type_of_expr_at(access.get_syntax_id(), access.get_position()),
            expected
        );
        assert_eq!(
            model.type_of_expr_at(access.get_syntax_id(), access.get_position()),
            expected
        );
    }
}

#[test]
fn test_computed_guards() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    for body in [
        "if rows[key] then mutate() local value = rows[key][other] end",
        "if rows[key] then local changed = mutate() local value = rows[key][other] end",
        "if rows[key] and mutate() then local value = rows[key][other] end",
        "if rows[key] and rows[key][other] then local value = rows[key][other] end",
        "if rows[key] ~= nil then local value = rows[key][other] end",
        "if nil ~= rows[key] then local value = rows[key][other] end",
        "if not rows[key] then return end local value = rows[key][other]",
        "if rows[key] == nil then return end local value = rows[key][other]",
        "if rows[key] then local unrelated = 1 local value = rows[key][other] end",
        "if rows[key] then local deferred = function() mutate() end local value = rows[key][other] end",
    ] {
        for library in [false, true] {
            let mut ws = if library {
                VirtualWorkspace::new_with_init_std_lib()
            } else {
                VirtualWorkspace::new()
            };
            assert!(
                ws.has_no_diagnostic(
                    DiagnosticCode::NeedCheckNil,
                    &format!(
                        r#"
---@param rows integer[][]
---@param key integer
---@param other integer
local function read(rows, key, other)
    {body}
end
"#
                    )
                ),
                "{body} (stdlib: {library})"
            );
        }
    }
}

#[test]
fn test_computed_guards_do_not_cross_mutations() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    for body in [
        "if rows[key] then key = nextkey local value = rows[key][other] end",
        "if rows[key] then rows = replacement local value = rows[key][other] end",
        "if rows[key] then rows[key] = nil local value = rows[key][other] end",
        "if rows[key] then alias[key] = nil local value = rows[key][other] end",
        "if rows[key] then local key = nextkey local value = rows[key][other] end",
        "if rows[key] then local deferred = function() local value = rows[key][other] end end",
        "if rows[key] then end local value = rows[key][other]",
        "if rows[key] or rows[key][other] then end",
        "if rows[key] == nil then local value = rows[key][other] end",
        "if rows[nextkey] then local value = rows[key][other] end",
    ] {
        let mut ws = VirtualWorkspace::new();
        assert!(
            !ws.has_no_diagnostic(
                DiagnosticCode::NeedCheckNil,
                &format!(
                    r#"
---@param rows integer[][]
---@param replacement integer[][]
---@param key integer
---@param nextkey integer
---@param other integer
local function read(rows, replacement, key, nextkey, other)
    local alias = rows
    {body}
end
"#
                )
            ),
            "{body}"
        );
    }
}

#[test]
fn test_nested_computed_guards() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    let mut ws = VirtualWorkspace::new_with_init_std_lib();
    assert!(ws.has_no_diagnostic(
        DiagnosticCode::NeedCheckNil,
        r#"
---@class Dispatcher
---@field Provided integer[][]
---@param dispatcher Dispatcher
---@param key integer
---@param other integer
local function read(dispatcher, key, other)
    if dispatcher.Provided[key] and dispatcher.Provided[key][other] then
        local count = dispatcher.Provided[key][other]
    end
end
"#
    ));
    let mut ws = VirtualWorkspace::new();
    assert!(ws.has_no_diagnostic(
        DiagnosticCode::NeedCheckNil,
        r#"
---@param rows integer[][]
---@param key integer
local function read(rows, key)
    if rows[key] then local first = rows[key][1] end
end
"#
    ));
}

#[test]
fn test_computed_primitive_guards() {
    use crate::{DiagnosticCode, LuaType, VirtualWorkspace};
    use emmylua_parser::{LuaAstNode, LuaIndexExpr};
    for body in [
        "if type(rows[key]) == 'table' then local observed = rows[key]; print(observed.name) end",
        "if type(rows[key]) == 'table' then local label = type(key); local text = tostring(key); local observed = rows[key]; print(observed.name) end",
        "if type(rows[key]) ~= 'string' then if type(rows[key]) ~= 'nil' then local observed = rows[key]; print(observed.name) end end",
        "if type(rows[key]) == 'string' then return end; if type(rows[key]) == 'nil' then return end; local observed = rows[key]; print(observed.name)",
        "if type(rows[key]) ~= 'string' then if rows[key] then local observed = rows[key]; print(observed.name) end end",
        "if 'table' == type(rows[key]) then local observed = rows[key]; print(observed.name) end",
        "if type(rows[key]) ~= 'table' then return end; local observed = rows[key]; print(observed.name)",
        "if not (type(rows[key]) == 'table') then return end; local observed = rows[key]; print(observed.name)",
    ] {
        let source = format!(
            r#"
        ---@param rows (table|string|nil)[]
        ---@param key integer
        local function read(rows, key) {body} end
        "#
        );
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(
            ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &source),
            "{body}"
        );
        let file = ws.def(&source);
        let model = ws.analysis.semantic_model(file);
        let pos = source.rfind("rows[key]").unwrap();
        let index = model
            .chunk()
            .unwrap()
            .descendants::<LuaIndexExpr>()
            .find(|i| u32::from(i.get_position()) as usize == pos)
            .unwrap();
        assert_eq!(
            model.type_of_expr_at(index.get_syntax_id(), index.get_position()),
            LuaType::Table,
            "{body}"
        );
    }
}

#[test]
fn test_computed_primitive_guards_keep_effect_boundaries() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    for body in [
        "if type(rows[key]) == 'table' then key = other; print(rows[key].name) end",
        "if type(rows[key]) == 'table' then rows[key] = nil; print(rows[key].name) end",
        "if type(rows[key]) == 'table' then rows = {}; print(rows[key].name) end",
        "if type(rows[key]) == 'table' then mutate(); print(rows[key].name) end",
        "if type(rows[key]) == 'table' then local changed = mutate(); print(rows[key].name) end",
        "if type(rows[other]) == 'table' then print(rows[key].name) end",
        "local type = function(_) return 'table' end; if type(rows[key]) == 'table' then print(rows[key].name) end",
    ] {
        let source = format!(
            r#"
        ---@param rows (table|string|nil)[]
        ---@param key integer
        ---@param other integer
        local function read(rows, key, other)
            local function mutate() rows[key] = nil end
            {body}
        end
        "#
        );
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(
            !ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &source),
            "{body}"
        );
    }
}

fn check_global_collection_guard(body: &str, safe: bool) {
    let mut ws = crate::VirtualWorkspace::new_with_init_std_lib();
    ws.def(
        r#"
---@class Entry
---@field label string
---@class Collection<K,V>: table<K,V>
---@alias Entries Collection<string, Entry?>
---@class Registry
---@field entries Entries
---@field array Entry[]
---@type Registry
registry = {}
---@type string
selected = ''
"#,
    );
    let source = format!(
        r#"
---@param key string
---@param other string
---@param flag boolean
---@param replacement Registry
---@param record {{id: string}}
local function label(key, other, flag, replacement, record)
    {body}
end
"#
    );
    assert_eq!(
        ws.has_no_diagnostic(crate::DiagnosticCode::NeedCheckNil, &source),
        safe,
        "{body}"
    );
}

#[test]
fn guarded_global_inherited_index_reads() {
    for body in [
        "if registry.entries[key] then refresh(); return registry.entries[key].label end",
        "if registry.entries[key] then local result = refresh(); return registry.entries[key].label end",
        "return registry.entries[key] and registry.entries[key].label or ''",
        "if registry.entries[key] then return registry.entries[key].label end",
        "if not registry.entries[key] then return end; return registry.entries[key].label",
        "local same = registry; return same.entries[key] and same.entries[key].label or ''",
        "return registry.entries[selected] and registry.entries[selected].label or ''",
        "return registry.entries[record.id] and registry.entries[record.id].label or ''",
        "return registry.entries['fixed'] and registry.entries['fixed'].label or ''",
        "if registry.array[1] then return registry.array[1].label end",
        "for i = 1, 10 do if registry.entries[key] then return registry.entries[key].label end end",
    ] {
        check_global_collection_guard(body, true);
    }
}

#[test]
fn guarded_global_index_facts_expire_on_mutations() {
    for body in [
        "return registry.entries[key].label",
        "if registry.entries[record.id] then record.id = other; return registry.entries[record.id].label end",
        "if registry.entries[key] then local _ENV = replacement; return registry.entries[key].label end",
        "return registry.entries[key] and registry.entries[other].label or ''",
        "if registry.entries[key] then key = other; return registry.entries[key].label end",
        "if registry.entries[selected] then selected = other; return registry.entries[selected].label end",
        "if registry.entries[key] then registry = replacement; return registry.entries[key].label end",
        "if registry.entries[key] then registry.entries[key] = nil; return registry.entries[key].label end",
        "if registry.entries[key] then local alias = registry.entries; alias[key] = nil; return registry.entries[key].label end",
        "if registry.entries[key] then local key = other; return registry.entries[key].label end",
        "if registry.entries[key] then local registry = replacement; return registry.entries[key].label end",
        "if registry.entries[key] then return function() return registry.entries[key].label end end",
    ] {
        check_global_collection_guard(body, false);
    }
}

#[test]
fn guarded_inherited_indexes_do_not_assume_pure_metamethods() {
    let mut ws = crate::VirtualWorkspace::new_with_init_std_lib();
    assert!(!ws.has_no_diagnostic(
        crate::DiagnosticCode::NeedCheckNil,
        r#"
---@class Entry
---@field label string
---@class Changing: table<string, Entry?>
---@field __index fun(self: Changing, key: string): Entry?
---@param changing Changing
---@param key string
local function label(changing, key)
    return changing[key] and changing[key].label or ''
end
"#
    ));
}

#[test]
fn test_computed_primitive_join_paths_keep_incoming_filters() {
    use crate::{LuaType, VirtualWorkspace};
    use emmylua_parser::{LuaAstNode, LuaIndexExpr};
    for (body, expected) in [
        (
            "if flag then if type(rows[key]) ~= 'table' then return end else if type(rows[key]) == 'string' then return end; if not rows[key] then return end end; local observed = rows[key]",
            LuaType::Table,
        ),
        (
            "if flag then if type(rows[key]) ~= 'string' then return end else if type(rows[key]) ~= 'table' then return end end; local observed = rows[key]",
            LuaType::from_vec(vec![LuaType::Table, LuaType::String]),
        ),
        (
            "if flag then if type(rows[key]) ~= 'table' then return end end; local observed = rows[key]",
            LuaType::from_vec(vec![LuaType::Table, LuaType::String, LuaType::Nil]),
        ),
    ] {
        let source = format!(
            "---@param rows (table|string|nil)[]\n---@param key integer\n---@param flag boolean\nlocal function read(rows, key, flag) {body} end"
        );
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file = ws.def(&source);
        let model = ws.analysis.semantic_model(file);
        let offset = source.rfind("rows[key]").unwrap();
        let index = model
            .chunk()
            .unwrap()
            .descendants::<LuaIndexExpr>()
            .find(|index| u32::from(index.get_position()) as usize == offset)
            .unwrap();
        assert_eq!(
            model.type_of_expr_at(index.get_syntax_id(), index.get_position()),
            expected,
            "{body}"
        );
    }
}

#[test]
fn computed_visible_call_bindings_invalidate_only_conflicting_receivers() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    let mut failures = Vec::new();
    for (setup, call, conflict) in [
        (
            "local M={} function M.clear(t,k) t[k]=nil end",
            "M.clear(rows,key)",
            true,
        ),
        (
            "local M={} function M.clear(t,k) t[k]=nil end",
            "M.clear(other,key)",
            false,
        ),
        (
            "local clear=function() end; clear=function() rows[key]=nil end",
            "clear()",
            true,
        ),
        (
            "local clear=function() rows[key]=nil end; clear=function() end",
            "clear()",
            false,
        ),
        (
            "local M={} function M:clear(t,k) t[k]=nil end",
            "M:clear(rows,key)",
            true,
        ),
        (
            "local M={} function M:clear(t,k) t[k]=nil end",
            "M:clear(other,key)",
            false,
        ),
        (
            "local alias=rows; local M={} function M.clear() alias[key]=nil end",
            "M.clear()",
            true,
        ),
        (
            "local M={} function M.clear() rows[key]=nil end",
            "opaque(rows,key)",
            false,
        ),
        (
            "local function clear(t,k) t[k]=nil end",
            "clear(other,key)",
            false,
        ),
        ("local rawset=function() end", "rawset(rows,key,nil)", false),
        ("", "rawset(other,key,nil)", false),
        ("", "rawset(rows,key,nil)", true),
        ("", "setmetatable(rows,{})", true),
        ("", "setmetatable(other,{})", false),
        (
            "local setmetatable=function() end",
            "setmetatable(rows,{})",
            false,
        ),
        ("", "table.remove(rows,key)", true),
        ("", "table.remove(other,key)", false),
        ("local remove=table.remove", "remove(rows,key)", true),
        (
            "table.remove=function() end",
            "table.remove(rows,key)",
            false,
        ),
        (
            "local M={} function M.clear(t) table.remove(t,key) end",
            "M.clear(rows)",
            true,
        ),
        (
            "local M={} function M.clear(t) table.remove(t,key) end",
            "M.clear(other)",
            false,
        ),
    ] {
        let source = format!(
            "---@param rows integer[][]\n---@param other integer[][]\n---@param key integer\nlocal function read(rows,other,key) {setup} if rows[key] then {call} local observed=rows[key][1] end end"
        );
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        if ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &source) == conflict {
            failures.push(format!("{setup}: {call}, expected conflict={conflict}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn computed_visible_calls_track_global_ancestors_and_key_dependencies() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    for (statement, conflict) in [
        ("M.replace(state)", true),
        ("M.replace(other)", false),
        ("M.rekey(state)", true),
        ("M.rekey(other)", false),
        ("M.clear_global()", true),
        ("opaque(state)", false),
    ] {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let src = format!(
            r#"
---@type integer[][]
global_rows = {{}}
---@class State
---@field rows integer[][]
---@field key integer
local M = {{}}
function M.replace(target) target.rows = {{}} end
function M.rekey(target) target.key = 2 end
function M.clear_global() global_rows[1] = nil end
---@param state State
---@param other State
local function read(state,other)
    if state.rows[state.key] and global_rows[1] then
        {statement}
        local observed = state.rows[state.key][1]
        local global_observed = global_rows[1][1]
    end
end
"#
        );
        assert_eq!(
            !ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &src),
            conflict,
            "{statement}"
        );
    }
}

#[test]
fn test_nonempty_array_length_index() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    for (guard, index, mutation, expected_warning) in [
        ("if not a[1] then return end", "a[#a]", "", false),
        ("if #a > 0 then", "a[#a]", "", false),
        ("if #a >= 1 then", "a[#a]", "", false),
        ("if #a == 1 then", "a[#a]", "", false),
        ("if #a <= 0 then return end", "a[#a]", "", false),
        ("", "a[#a]", "", true),
        ("if #a <= 1 then", "a[#a]", "", true),
        ("if 1 >= #a then", "a[#a]", "", true),
        ("if 1 > #a then", "a[#a]", "", true),
        ("if #a == 0 then", "a[#a]", "", true),
        ("if a[1] then return end", "a[#a]", "", true),
        ("if not a[1] then return end", "b[#b]", "", true),
        ("if not a[1] then return end", "a[#b]", "", true),
        ("if not a[1] then return end", "a[#a]", "a[1] = nil", true),
        ("if not a[1] then return end", "a[#a]", "a = {}", true),
        (
            "if not a[1] then return end",
            "a[#a]",
            "local alias = a; alias[1] = nil",
            true,
        ),
        ("if not a[1] then return end", "a[#a]", "mutate(a)", true),
        (
            "if not a[1] then return end",
            "a[#a]",
            "local ignored = mutate(a)",
            true,
        ),
    ] {
        let closing = if guard.ends_with("then") { "end" } else { "" };
        let source = format!(
            r#"
            ---@param a string[]
            ---@param b string[]
            function example(a, b)
                {guard}
                {mutation}
                ---@type string
                local s = {index}
                {closing}
            end
        "#
        );
        let mut ws = VirtualWorkspace::new();
        assert_eq!(
            ws.has_no_diagnostic(DiagnosticCode::AssignTypeMismatch, &source),
            !expected_warning,
            "{source}"
        );
    }
}

#[test]
fn nonempty_length_guard_survives_unrelated_predicate_calls() {
    for condition in [
        "#a > 0",
        "a and #a > 0 and count() > 0",
        "count() > 0 and a and #a > 0",
    ] {
        let mut ws = crate::VirtualWorkspace::new_with_init_std_lib();
        assert!(
            ws.has_no_diagnostic(
                crate::DiagnosticCode::ParamTypeMismatch,
                &format!(
                    r#"
            ---@return integer
            local function count() return 1 end
            ---@param key string
            local function consume(key) end
            ---@param a string[]
            local function drain(a)
                while {condition} do
                    local key = a[#a]
                    consume(key)
                    table.remove(a)
                end
            end
        "#
                )
            ),
            "{condition}"
        );
    }
}

#[test]
fn nonempty_length_guard_rejects_mutating_predicates() {
    for mutation in [
        "table.remove(a)",
        "rawset(a, 1, nil)",
        "mutate(a)",
        "change()",
        "(function() a[1] = nil end)()",
    ] {
        let mut ws = crate::VirtualWorkspace::new_with_init_std_lib();
        assert!(
            !ws.has_no_diagnostic(
                crate::DiagnosticCode::ParamTypeMismatch,
                &format!(
                    r#"
            ---@param key string
            local function consume(key) end
            ---@param a string[]
            local function drain(a)
                local function change() a[1] = nil end
                if #a > 0 then
                    {mutation}
                    consume(a[#a])
                end
            end
        "#
                )
            ),
            "{mutation}"
        );
    }
}

#[cfg(test)]
mod equality_nullability_tests {
    use crate::{DiagnosticCode, VirtualWorkspace};

    fn check(existing_type: &str, guard: &str, expect_no_diagnostic: bool) {
        check_with_other_type(existing_type, "Distance?", guard, expect_no_diagnostic);
    }

    fn check_with_other_type(
        existing_type: &str,
        other_type: &str,
        guard: &str,
        expect_no_diagnostic: bool,
    ) {
        let mut ws = VirtualWorkspace::new();
        let source = format!(
            r#"
---@class Distance
---@field id integer
---@field value number?
---@alias RequiredDistance Distance
---@alias OptionalDistance Distance?
---@alias NestedOptionalDistance OptionalDistance|boolean
---@alias MaybeDistance<T> T?
---@param existing {existing_type}
---@param maybe {other_type}
---@param enabled boolean
local function probe(existing, maybe, enabled)
    {guard}
end
"#
        );
        assert_eq!(
            ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &source),
            expect_no_diagnostic,
            "existing: {existing_type}; other: {other_type}; {guard}"
        );
    }

    #[test]
    fn equality_nullability_required_parameter_survives_equivalent_guards() {
        // Member prefixes must remain non-nullable for both writes and reads.
        for guard in [
            "if maybe ~= existing then return end; existing.value = 1",
            "if existing ~= maybe then return end; return existing.value",
            "if maybe ~= existing then else return existing.value end",
            "if not (maybe == existing) then return end; return existing.value",
            "if maybe == existing then return existing.value end",
            "if not enabled or maybe ~= existing then return end; return existing.value",
        ] {
            check("Distance", guard, true);
        }
    }

    #[test]
    fn equality_nullability_preserves_an_earlier_guard() {
        for guard in [
            "if not existing then return end; if maybe == existing then return existing.value end",
            "if existing == nil then return end; if existing ~= maybe then return end; existing.value = 1",
            "if not existing then return end; if existing == maybe then maybe = nil end; return existing.value",
        ] {
            check("Distance?", guard, true);
            check_with_other_type("Distance?", "OptionalDistance", guard, true);
        }
    }

    #[test]
    fn equality_nullability_preserves_guard_when_clearing_an_entry() {
        check_with_other_type(
            "Distance?",
            "Distance[]",
            r#"
            if not existing then return end
            if maybe[existing.id] == existing then
                maybe[existing.id] = nil
            end
            return existing.value
            "#,
            true,
        );
    }

    #[test]
    fn equality_nullability_discards_guard_after_reassignment() {
        check(
            "Distance?",
            "if not existing then return end; existing = nil; if maybe == existing then return existing.value end",
            false,
        );
    }

    #[test]
    fn equality_nullability_respects_declared_type_with_unknown_initializer() {
        check(
            "unknown",
            r#"
            ---@type Distance
            local item = existing
            if item == maybe then return item.id end
            "#,
            true,
        );
    }

    #[test]
    fn equality_nullability_checks_loop_back_edges() {
        for (write, safe) in [("", true), ("existing = nil", false)] {
            check_with_other_type(
                "Distance?",
                "Distance[]",
                &format!(
                    r#"
                    if not existing then return end
                    for i = 1, 10 do
                        if maybe[i] == existing then return existing.id end
                        {write}
                    end
                    "#
                ),
                safe,
            );
        }
    }

    #[test]
    fn equality_nullability_does_not_treat_a_falsy_test_as_a_write() {
        for (write, safe) in [("", true), ("existing = nil", false)] {
            check(
                "Distance?",
                &format!(
                    r#"
                existing = maybe
                if not existing then return end
                while enabled do
                    if maybe == existing then print(existing.id) end
                    {write}
                    if not existing then print("missing") end
                end
                "#
                ),
                safe,
            );
        }
    }

    #[test]
    fn equality_nullability_respects_an_explicit_contract_on_unknown_writes() {
        for (value, safe) in [("get_unknown()", true), ("nil", false)] {
            check(
                "Distance",
                &format!(
                    r#"
                ---@type Distance
                local item = existing
                while enabled do
                    if maybe == item then print(item.id) end
                    item = {value}
                end
                "#
                ),
                safe,
            );
        }
    }

    #[test]
    fn equality_nullability_reentry_recognizes_direct_presence_proofs() {
        for proof in [
            "if item == nil then return end",
            "if nil == item then return end",
            "assert(item)",
            "---@cast item -nil",
        ] {
            check(
                "Distance",
                &format!(
                    r#"
                local item = existing
                while enabled do
                    if maybe == item then print(item.id) end
                    item = maybe
                    {proof}
                    print("next")
                end
                "#
                ),
                true,
            );
        }
    }

    #[test]
    fn equality_nullability_rechecks_while_headers() {
        check(
            "Distance?",
            r#"
            while existing do
                if maybe == existing then print(existing.id) end
                existing = maybe
            end
            "#,
            true,
        );
        check(
            "Distance?",
            r#"
            if not existing then return end
            while maybe == existing do
                print(existing.id)
                existing = nil
            end
            "#,
            false,
        );
    }

    #[test]
    fn equality_nullability_loop_casts_use_the_last_change_to_nil() {
        for (write, cast, safe) in [
            ("existing = maybe", "-nil, +string", true),
            ("existing = maybe", "Distance", true),
            ("existing = maybe", "Distance?", false),
            ("", "+nil", false),
            ("", "+nil, -nil", true),
            ("", "Distance?", false),
        ] {
            check(
                "Distance?",
                &format!(
                    r#"
                if not existing then return end
                while enabled do
                    if maybe == existing then print(existing.id) end
                    {write}
                    ---@cast existing {cast}
                    print("next")
                end
                "#
                ),
                safe,
            );
        }
    }

    #[test]
    fn equality_nullability_loop_assignment_from_any_respects_the_contract() {
        check(
            "Distance",
            r#"
            ---@type any
            local other
            ---@type Distance
            local item = existing
            while enabled do
                if maybe == item then print(item.id) end
                item = other
            end
            "#,
            true,
        );
    }

    #[test]
    fn equality_nullability_rechecked_within_loop() {
        for body in [
            r#"
            for i = 1, 10 do
                local item = existing
                if not item then return end
                if maybe == item then print(item.id) end
                item = nil
            end
            "#,
            r#"
            existing = maybe
            if not existing then return end
            repeat
                if existing == maybe then print(existing.id) end
            until enabled
            "#,
            r#"
            while enabled do
                if not existing then return end
                if maybe == existing then print(existing.id) end
                existing = nil
            end
            "#,
        ] {
            check("Distance?", body, true);
        }
    }

    #[test]
    fn equality_nullability_backward_goto() {
        check(
            "Distance?",
            r#"
            if not existing then return end
            ::again::
            if existing == maybe then return existing.id end
            existing = nil
            goto again
            "#,
            false,
        );
    }

    #[test]
    fn equality_nullability_uses_the_loop_that_contains_the_write() {
        check_with_other_type(
            "Distance?",
            "Distance[]",
            r#"
            while enabled do
                if not existing then return end
                for i = 1, 10 do
                    if maybe[i] == existing then print(existing.id) end
                end
                existing = nil
            end
            "#,
            true,
        );
        check(
            "Distance?",
            r#"
            ::first::
            existing = nil
            if enabled then goto first end
            existing = maybe
            if not existing then return end
            ::second::
            if existing == maybe then print(existing.id) end
            if enabled then goto second end
            "#,
            true,
        );
    }

    #[test]
    fn equality_nullability_preserves_warnings_across_loop_writes() {
        for body in [
            r#"for i = 1, 10 do
                if enabled then existing = nil; goto continue end
                if maybe[i] == existing then print(existing.id) end
                ::continue::
            end"#,
            r#"for i = 1, 10 do
                if existing ~= 5 then
                    if maybe[i] == existing then print(existing.id) end
                end
                existing = nil
            end"#,
            r#"repeat
                if existing == maybe[1] then print(existing.id) end
                existing = nil
            until enabled"#,
        ] {
            let guard = format!("if not existing then return end; {body}");
            check_with_other_type("Distance?", "Distance[]", &guard, false);
        }
    }

    #[test]
    fn equality_nullability_preserves_a_non_nil_loop_write() {
        check_with_other_type(
            "Distance?",
            "Distance[]",
            r#"
            if not existing then return end
            local fallback = existing
            for i = 1, 10 do
                if maybe[i] == existing then print(existing.id) end
                existing = fallback
            end
            "#,
            true,
        );
    }

    #[test]
    fn equality_nullability_uses_last_proof_on_each_back_edge() {
        for body in [
            r#"
            while enabled do
                if maybe == item then print(item.id) end
                item = nil
                item = existing
            end
            "#,
            r#"
            ::again::
            if maybe == item then print(item.id) end
            item = nil
            item = existing
            if enabled then goto again end
            "#,
            r#"
            while enabled do
                if maybe == item then print(item.id) end
                item = maybe
                if not item then return end
            end
            "#,
        ] {
            check("Distance", &format!("local item = existing; {body}"), true);
        }
        // A path that skips the overwrite can still carry nil.
        check(
            "Distance",
            r#"
            local item = existing
            while enabled do
                if maybe == item then print(item.id) end
                item = nil
                if enabled then item = existing end
            end
            "#,
            false,
        );
    }

    #[test]
    fn equality_nullability_bounds_recursive_and_unknown_writes() {
        for rhs in ["item.next", "get_unknown()"] {
            let body = format!(
                r#"
                ---@class Node
                ---@field next Node?
                ---@type Node?
                local item
                ---@type Node?
                local other
                if not item then return end
                while enabled do
                    if other == item then
                        print(item.next)
                        item = {rhs}
                    end
                end
                "#
            );
            check("Distance?", &body, false);
        }
    }

    #[test]
    fn equality_nullability_rechecks_inferred_locals_on_reentry() {
        check_with_other_type(
            "Distance",
            "Distance[]",
            r#"
            local item = existing
            for i = 1, 10 do
                if maybe[i] == item then print(item.id) end
                item = nil
            end
            "#,
            false,
        );
    }

    #[test]
    fn equality_nullability_keeps_warnings_in_compound_loop_conditions() {
        for condition in [
            "if enabled and maybe == existing then print(existing.id) end",
            "if not enabled or maybe ~= existing then return end; print(existing.id)",
        ] {
            let body = format!(
                "if not existing then return end; while enabled do {condition}; existing = nil end"
            );
            check("Distance?", &body, false);
        }
    }

    #[test]
    fn equality_nullability_optional_parameters_can_both_be_nil() {
        for guard in [
            "if maybe ~= existing then return end; return existing.value",
            "if maybe ~= existing then return end; existing.value = 1",
            "if existing == maybe then return existing.value end",
        ] {
            check("Distance?", guard, false);
        }
    }

    #[test]
    fn equality_nullability_inequality_does_not_prove_presence() {
        check(
            "Distance?",
            "if maybe ~= existing then return existing.value end",
            false,
        );
        check(
            "Distance?",
            "if maybe == existing then return end; return existing.value",
            false,
        );
    }

    #[test]
    fn equality_nullability_required_parameter_survives_equality_false_branch() {
        for guard in [
            "if maybe == existing then return end; return existing.value",
            "if existing == maybe then return end; existing.value = 1",
        ] {
            check("Distance", guard, true);
        }
    }

    fn check_optional_equality_with_unconstrained_type(existing_type: &str) {
        for guard in [
            "if maybe == existing then return existing.value end",
            "if existing == maybe then return existing.value end",
            "if maybe ~= existing then return end; return existing.value",
            "if existing ~= maybe then return end; return existing.value",
        ] {
            check(existing_type, guard, false);
        }
    }

    #[test]
    fn equality_nullability_unknown_declaration_can_equal_nil() {
        check_optional_equality_with_unconstrained_type("unknown");
    }

    #[test]
    fn equality_nullability_any_declaration_can_equal_nil() {
        check_optional_equality_with_unconstrained_type("any");
    }

    #[test]
    fn equality_nullability_required_parameter_survives_other_operand_aliases() {
        for other_type in [
            "OptionalDistance",
            "NestedOptionalDistance",
            "MaybeDistance<Distance>",
        ] {
            for guard in [
                "if maybe == existing then return existing.value end",
                "if existing == maybe then return existing.value end",
                "if maybe ~= existing then return end; return existing.value",
                "if existing ~= maybe then return end; existing.value = 1",
            ] {
                check_with_other_type("Distance", other_type, guard, true);
            }
        }
    }

    #[test]
    fn equality_nullability_other_operand_aliases_can_still_be_nil() {
        for other_type in [
            "OptionalDistance",
            "NestedOptionalDistance",
            "MaybeDistance<Distance>",
        ] {
            for guard in [
                "if maybe == existing then return existing.value end",
                "if existing == maybe then return existing.value end",
                "if maybe ~= existing then return end; return existing.value",
                "if existing ~= maybe then return end; existing.value = 1",
            ] {
                check_with_other_type("Distance?", other_type, guard, false);
            }
        }
    }

    #[test]
    fn equality_nullability_respects_aliased_declaration_contracts() {
        for guard in [
            "if maybe == existing then return existing.value end",
            "if maybe ~= existing then return end; return existing.value",
        ] {
            check("RequiredDistance", guard, true);
            check("OptionalDistance", guard, false);
            check("NestedOptionalDistance", guard, false);
            check("MaybeDistance<Distance>", guard, false);
        }
    }
}

#[test]
fn guarded_optional_reference_field_after_many_loop_merges() {
    let mut ws = crate::VirtualWorkspace::new_with_init_std_lib();
    let mut source = String::from(
        r#"
---@class SignalValue
---@field name string
---@class Signal
---@field value? SignalValue
---@param values boolean[]
---@param signal Signal?
local function f(values, signal)
"#,
    );
    for _ in 0..12 {
        source.push_str("for _, value in pairs(values) do print(value) end\n");
    }
    source.push_str("local color = (signal and signal.value and signal.value.name == 'blue') and 'blue' or 'yellow'\nend");
    assert!(ws.has_no_diagnostic(crate::DiagnosticCode::NeedCheckNil, &source));
    let unguarded = source.replace("signal.value and ", "");
    assert!(!ws.has_no_diagnostic(crate::DiagnosticCode::NeedCheckNil, &unguarded));
}

#[test]
fn array_field_bounds_require_an_unchanged_dense_sequence() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    let read = "print(obj.entries[i].value)";
    let default_range = "1, #obj.entries";
    for (range, body, safe) in [
        (
            "2, #obj.entries",
            "print(obj.entries[i].value); obj.entries[i] = nil",
            true,
        ),
        (
            default_range,
            "result.by_id[obj.entries[i].value] = nil",
            true,
        ),
        ("1, #other.entries", read, false),
        ("0, #obj.entries", read, false),
        ("1, #obj.entries + 1", read, false),
        ("1, #obj.entries, -1", read, false),
        (
            default_range,
            "obj.entries = {}; print(obj.entries[i].value)",
            false,
        ),
        (
            default_range,
            "obj = other; print(obj.entries[i].value)",
            false,
        ),
        (
            default_range,
            "local i = 7; print(obj.entries[i].value)",
            false,
        ),
        (
            default_range,
            "i = i + 1; print(obj.entries[i].value)",
            false,
        ),
        (
            default_range,
            "print(obj.entries[i].value); obj.entries[i] = nil; print(obj.entries[i].value)",
            false,
        ),
        (
            default_range,
            "print(obj.entries[i].value); obj.entries[i+1] = nil",
            false,
        ),
        (
            default_range,
            "obj.entries[i+1] = nil; print(obj.entries[i].value)",
            false,
        ),
        (
            default_range,
            "print(obj.entries[i].value); local a = obj.entries; a[i+1] = nil",
            false,
        ),
        (
            default_range,
            "print(obj.entries[i].value); table.remove(obj.entries)",
            false,
        ),
        (
            default_range,
            "table.remove(obj.entries); print(obj.entries[i].value)",
            false,
        ),
        (
            default_range,
            "while cond do print(obj.entries[i].value); obj.entries[i]=nil end",
            false,
        ),
        (
            default_range,
            "::again:: print(obj.entries[i].value); obj.entries[i]=nil; goto again",
            false,
        ),
        (
            default_range,
            "result.by_id = obj.entries; print(obj.entries[i].value); result.by_id[i+1]=nil",
            false,
        ),
        (
            default_range,
            "local function later() print(obj.entries[i].value) end",
            false,
        ),
        (
            default_range,
            "obj.entries[i]=nil; print(obj.entries[i].value)",
            false,
        ),
        (
            default_range,
            "local o=obj; o.entries={}; print(obj.entries[i].value)",
            false,
        ),
        (
            default_range,
            "result.by_id[obj.entries[i].value]=nil; result.by_id=obj.entries",
            false,
        ),
        (
            default_range,
            "local r=result; r.by_id=obj.entries; result.by_id[obj.entries[i].value]=nil",
            false,
        ),
        // Opaque calls intentionally preserve facts. The visible clear below must invalidate them.
        (
            default_range,
            "mutate(obj); print(obj.entries[i].value)",
            true,
        ),
        (
            default_range,
            "print(obj.entries[i].value); table.remove(alias)",
            false,
        ),
        (
            default_range,
            "print(obj.entries[i].value); rawset(alias, i+1, nil)",
            false,
        ),
        (
            default_range,
            "print(obj.entries[i].value); rawset(obj.entries, i+1, nil)",
            false,
        ),
        (
            default_range,
            "for j=1,2 do print(obj.entries[i].value) end",
            false,
        ),
        (
            default_range,
            "local pairs=custom; result.by_id[obj.entries[i].value]=nil; for k in pairs(result.by_id) do print(k) end",
            false,
        ),
        (default_range, "seen[obj.entries[i].value]=true", true),
        (
            default_range,
            "print(obj.entries[i].value); obj.entries={}",
            false,
        ),
        (
            default_range,
            "print(obj.entries[i].value); obj=other",
            false,
        ),
        (
            default_range,
            "print(obj.entries[i].value); alias[i+1]=nil",
            false,
        ),
        (
            default_range,
            "print(obj.entries[i].value); other.entries[i+1]=nil",
            false,
        ),
        (
            default_range,
            "local function clear() obj.entries = {} end; clear(); print(obj.entries[i].value)",
            false,
        ),
        (
            default_range,
            "seen = obj.entries; print(obj.entries[i].value); seen[i+1]=nil",
            false,
        ),
        (
            default_range,
            "result.by_id[obj.entries[i].value]=nil; for k in pairs(result.by_id) do print(k) end",
            true,
        ),
    ] {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let source = format!(
            r#"
---@class Item
---@field value integer
---@class Container
---@field entries Item[]
---@param obj Container
---@param other Container
local function scan(obj, other)
    local result = {{by_id={{}}}}
    local seen = {{}}
    local alias = obj.entries
    for i = {range} do
        {body}
    end
end
"#
        );
        assert_eq!(
            ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &source),
            safe,
            "{source}"
        );
    }
}

#[test]
fn array_field_bounds_reject_an_escaped_output_field() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    let mut ws = VirtualWorkspace::new_with_init_std_lib();
    assert!(!ws.has_no_diagnostic(
        DiagnosticCode::NeedCheckNil,
        r#"
---@class Item
---@field value integer
---@class Container
---@field entries Item[]
---@param obj Container
---@param other Container
local function scan(obj, other)
    local result = {by_id={}}
    other.entries = result.by_id
    for i = 1, #obj.entries do
        result.by_id[obj.entries[i].value] = nil
    end
end
"#
    ));
}

#[test]
fn array_field_bounds_distinguish_fresh_typed_outputs_from_aliases() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    for (initializer, setup, safe) in [
        ("by_id = {}", "", true),
        ("other = {}, by_id = {}", "", true),
        ("by_id = obj.entries", "", false),
        ("by_id = {}, by_id = obj.entries", "", false),
        ("by_id = {}, [key] = obj.entries", "", false),
        (r#"by_id = {}, ["by_id"] = obj.entries"#, "", false),
        ("other = {}", "", false),
        (
            "by_id = {}",
            "local alias = result; alias.by_id = obj.entries",
            false,
        ),
        ("by_id = {}", "result = { by_id = obj.entries }", false),
        ("by_id = {}", "result.by_id = obj.entries", false),
        ("by_id = {}", "obj.entries = result.by_id", false),
    ] {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let source = format!(
            r#"
---@class Item
---@field value integer
---@class Container
---@field entries Item[]
---@class Output
---@field by_id Item[]
---@field other? Item[]
---@param obj Container
---@param key string
local function scan(obj, key)
    ---@type Output
    local result = {{ {initializer} }}
    {setup}
    for i = 2, #obj.entries do
        result.by_id[obj.entries[i].value] = nil
    end
end
"#
        );
        assert_eq!(
            ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &source),
            safe,
            "{source}"
        );
    }
}
