use synthcode_core::compact_chat_messages;
use synthcode_core::provider::{ChatMessage, ToolCall};
use serde_json::json;

#[test]
fn compaction_preserves_tool_call_result_group() {
    let mut msgs = vec![
        ChatMessage::system("sys"),
        ChatMessage::user("u1"),
        ChatMessage::assistant("a1".to_string(), vec![ToolCall { id:"c1".to_string(), name:"read_file".to_string(), arguments: json!({"path":"x"}) }]),
        ChatMessage::tool_result("c1", "tool-output-1"),
        ChatMessage::user("u2"),
        ChatMessage::assistant("a2".to_string(), vec![]),
        ChatMessage::user("u3"),
        ChatMessage::assistant("a3".to_string(), vec![]),
    ];
    // Force compaction with a small budget but large enough to keep tail.
    let removed = compact_chat_messages(&mut msgs, 120);
    // No orphan tool results: every tool result must be preceded by an assistant with tool_calls.
    for (i, m) in msgs.iter().enumerate() {
        if matches!(m.role, synthcode_core::provider::Role::Tool) {
            assert!(i > 0);
            let prev = &msgs[i-1];
            let ok = matches!(prev.role, synthcode_core::provider::Role::Assistant) && !prev.tool_calls.is_empty()
                || matches!(prev.role, synthcode_core::provider::Role::Tool);
            assert!(ok, "orphan tool result at {i}: {:?}", msgs);
        }
    }
    // The assistant+tool pair should be kept together or dropped together.
    let has_tool = msgs.iter().any(|m| matches!(m.role, synthcode_core::provider::Role::Tool));
    let has_call = msgs.iter().any(|m| matches!(m.role, synthcode_core::provider::Role::Assistant) && !m.tool_calls.is_empty());
    assert_eq!(has_tool, has_call, "split pair: {:?}", msgs);
    // removed count should be sane
    assert!(removed <= 3, "removed={removed}");
}

#[test]
fn compaction_truncates_oversized_single_message() {
    let big = "x".repeat(50_000);
    let mut msgs = vec![
        ChatMessage::system("sys"),
        ChatMessage::user(big),
        ChatMessage::assistant("ok".to_string(), vec![]),
    ];
    let _removed = compact_chat_messages(&mut msgs, 10_000);
    // should not drop the user turn entirely; should truncate content
    assert!(msgs.iter().any(|m| matches!(m.role, synthcode_core::provider::Role::User)));
    let user = msgs.iter().find(|m| matches!(m.role, synthcode_core::provider::Role::User)).unwrap();
    assert!(user.content.chars().count() < 30_000);
    assert!(user.content.contains("truncated"));
}

#[test]
fn compaction_respects_config_driven_threshold() {
    // Build messages totaling ~500 chars.
    let mut msgs = vec![ChatMessage::system("sys")];
    for i in 0..10 {
        msgs.push(ChatMessage::user(format!("user-{i} {}", "m".repeat(40))));
        msgs.push(ChatMessage::assistant(format!("assistant-{i} {}", "n".repeat(40)), vec![]));
    }
    let total: usize = msgs.iter().map(|m| m.content.len()).sum();
    assert!(total > 500);

    let mut small_budget = msgs.clone();
    let removed_small = compact_chat_messages(&mut small_budget, 400);
    assert!(removed_small > 0, "should compact under small budget");

    let mut big_budget = msgs.clone();
    let removed_big = compact_chat_messages(&mut big_budget, 100_000);
    assert_eq!(removed_big, 0, "should not compact under big budget");
    assert_eq!(big_budget.len(), msgs.len());
}

// Regression (reviewer P1 #5 / Top-5 risk #5): a `Role::User` message
// interleaved *inside* a tool-result run must not orphan the tail tool
// results after a compaction drop. Before the fix, the group scanner stopped
// at the first non-tool message, so `Tool(c2)` became its own group and was
// dropped while `Assistant(c1,c2)` was kept — leaving `c2` with no result.
//
// The fixture is sized so the interleaved group is the LAST droppable group:
// with a budget of 120 chars, compaction drops the two leading user/assistant
// turns (groups 1..4), and the budget is still exceeded only if the tool group
// (assistant + c1 + interleaved user + c2) is also dropped. The invariant
// checked below — tail `c2` and its `Assistant(c1,c2)` kept or dropped
// atomically — fails on pre-fix code because the split group `[a1, c1]` is
// dropped while the orphaned `Tool(c2)` group is kept.
#[test]
fn compaction_interleaved_user_inside_tool_run_does_not_orphan_tail_result() {
    let big = "x".repeat(600);
    let mut msgs = vec![
        ChatMessage::system("sys"),
        // Leading filler turns: cheaply droppable, sized to force a drop.
        ChatMessage::user(&big),
        ChatMessage::assistant(big.clone(), vec![]),
        // The interleaved tool group under test.
        ChatMessage::assistant(
            "a1".to_string(),
            vec![
                ToolCall {
                    id: "c1".to_string(),
                    name: "read_file".to_string(),
                    arguments: json!({"path": "x"}),
                },
                ToolCall {
                    id: "c2".to_string(),
                    name: "write_file".to_string(),
                    arguments: json!({"path": "y", "content": "z"}),
                },
            ],
        ),
        ChatMessage::tool_result("c1", "tool-output-1"),
        // Interleaved foreign user message inside the c1/c2 tool-result run.
        ChatMessage::user("interleaved note"),
        ChatMessage::tool_result("c2", "tool-output-2"),
        // Tail groups (kept by COMPACTION_KEEP_TAIL_GROUPS).
        ChatMessage::user("u2"),
        ChatMessage::assistant("a2".to_string(), vec![]),
    ];
    // 80-char budget forces the droppable groups (the two 600-char filler
    // messages and the interleaved tool group) to be dropped; only the tail
    // user/assistant turn is kept. On pre-fix code the interleaved group is
    // split into [a1,c1] / user / [c2], so the drop window lands on
    // [a1,c1] and the orphaned [c2] group survives → orphan detected.
    let removed = compact_chat_messages(&mut msgs, 80);
    assert!(removed > 0, "compaction must drop at least one group; got removed={removed}");

    // Invariant: the c2 tail result and its assistant tool_call must be kept
    // or dropped atomically. Pre-fix, `Tool(c2)` was its own group and could
    // survive a drop of the `[a1, c1]` group, orphaning the tail result.
    let has_tool_result = |id: &str| msgs.iter().any(|m| m.tool_call_id.as_deref() == Some(id));
    let assistant_call_present = msgs.iter().any(|m| {
        matches!(m.role, synthcode_core::provider::Role::Assistant)
            && m.tool_calls
                .iter()
                .any(|tc| matches!(tc.id.as_str(), "c1" | "c2"))
    });
    assert_eq!(
        has_tool_result("c2"),
        assistant_call_present,
        "orphan: c2 tool_result present={} but its Assistant(c1,c2) present={}; msgs={:?}",
        has_tool_result("c2"),
        assistant_call_present,
        msgs
    );
    // If the interleaved group was kept, the c1 result must be present too
    // (the whole run is atomic); if it was dropped, c1 is gone as well.
    assert_eq!(
        has_tool_result("c1"),
        assistant_call_present,
        "run split: c1/c2 presence disagrees with assistant group; msgs={:?}",
        msgs
    );
}
