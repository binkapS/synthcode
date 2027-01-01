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
