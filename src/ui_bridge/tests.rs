use super::ai_stream::AiStreamAcc;
use crate::UiPreviewChip;
use crate::extensions::ai_chat::AiStreamEvent::*;
use crate::inspector::{ChipAction, PreviewChip, parse_ai_markdown_blocks};

#[test]
fn preview_chip_wire_values_match_click_handlers() {
    for (action, kind, payload) in [
        (ChipAction::Action("copy"), "action", "copy"),
        (ChipAction::Query("f "), "query", "f "),
        (ChipAction::Ai("Explain"), "ai", "Explain"),
        (ChipAction::Snap("wm:left_half"), "snap", "wm:left_half"),
        (ChipAction::Copy("#60CDFF".into()), "copy", "#60CDFF"),
    ] {
        let chip = UiPreviewChip::from(&PreviewChip {
            label: "Label".into(),
            action,
        });
        assert_eq!(chip.label.as_str(), "Label");
        assert_eq!(chip.kind.as_str(), kind);
        assert_eq!(chip.payload.as_str(), payload);
    }
}

#[test]
fn ai_stream_coalesces_deltas_and_rejects_cancelled_generation() {
    let mut old = AiStreamAcc::default();
    assert!(old.push(Delta("Start\n```rs\n  let ".into())));
    assert!(!old.push(Delta("x = 1;".into())));
    let partial = old.flush(1, 1).unwrap();
    assert!(!partial.done);
    assert_eq!(
        parse_ai_markdown_blocks(&partial.text.unwrap()),
        [("Start".into(), false), ("  let x = 1;".into(), true)]
    );
    assert!(old.push(Delta("\n```\nEnd".into())));
    assert!(!old.push(Cancelled));
    assert!(old.flush(1, 2).is_none());

    let mut cancelled = AiStreamAcc::default();
    assert!(cancelled.push(Delta("discard".into())));
    assert!(!cancelled.push(Cancelled));
    let stopped = cancelled.flush(2, 2).unwrap();
    assert!(stopped.done && stopped.text.is_none());

    let mut current = AiStreamAcc::default();
    assert!(current.push(Delta("New\n```".into())));
    assert!(!current.push(Delta("js\n  run();\n```\nOK".into())));
    assert!(!current.push(Done));
    let answer = current.flush(3, 3).unwrap();
    assert!(answer.done);
    assert_eq!(
        parse_ai_markdown_blocks(&answer.text.unwrap()),
        [
            ("New".into(), false),
            ("  run();".into(), true),
            ("OK".into(), false)
        ]
    );
    let mut failed = AiStreamAcc::default();
    assert!(failed.push(Delta("Partial".into())));
    assert!(!failed.push(Error("offline".into())));
    let failure = failed.flush(4, 4).unwrap();
    assert!(failure.done);
    assert!(!failed.push(Delta("late".into())));
    assert_eq!(failure.text.as_deref(), Some("Partial\n\n[Error: offline]"));
}
