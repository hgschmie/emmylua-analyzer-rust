use super::{DeclJoin, DeclTracePurpose, LuaType};

fn merge_decl_traces(purpose: &DeclTracePurpose, traces: [Option<LuaType>; 2]) -> LuaType {
    let mut join = DeclJoin::default();
    for trace in traces {
        join.add(purpose, trace);
    }
    join.finish(purpose)
}

#[test]
fn incomplete_declaration_traces_do_not_prove_unreachability() {
    use DeclTracePurpose::{AssignTarget, ReadContract, ReadValue};
    use LuaType::{Never, Unknown};

    assert_eq!(merge_decl_traces(&ReadValue, [Some(Never), None]), Unknown);
    assert_eq!(merge_decl_traces(&ReadValue, [None, Some(Never)]), Unknown);
    assert_eq!(
        merge_decl_traces(&ReadValue, [Some(Never), Some(Never)]),
        Never
    );
    assert_eq!(
        merge_decl_traces(&ReadValue, [Some(Never), Some(LuaType::String)]),
        LuaType::String
    );
    for purpose in [ReadContract(LuaType::String), AssignTarget(None)] {
        assert_eq!(
            merge_decl_traces(&purpose, [Some(Never), Some(Never)]),
            Unknown
        );
    }
}
