// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;

const ASK: &str = "--decision --key layout Which? --choice List --choice Grid --recommend Grid --consequence Denser";

// [queue.person-answers]
#[test]
fn only_a_waiting_question_with_one_recommended_choice_can_be_a_decision() {
    let Plan::Ask(body, Some(5)) = ask(&args(&format!("{ASK} --wait 5"))).unwrap() else {
        panic!("expected a question");
    };
    assert_eq!(body["key"], "layout");
    assert_eq!(body["decision"]["choices"], json!(["List", "Grid"]));
    assert_eq!(body["decision"]["recommend"], "Grid");
    assert_eq!(body["decision"]["consequence"], "Denser");
    for reject in [
        "--before path",
        "--after path",
        "--many",
        "--forum",
        "--no-wait",
        "--wait 0",
        "--choice Grid",
        "--key other",
        "--recommend List",
        "--decision",
        "--expires-at 2030-03-15T12:00:00.000Z",
        "--permission",
    ] {
        assert!(ask(&args(&format!("{ASK} {reject}"))).is_err(), "{reject}");
    }
    for missing in [
        "--decision",
        "--key layout",
        "--choice List",
        "--recommend Grid",
        "--consequence Denser",
    ] {
        assert!(ask(&args(&ASK.replace(missing, ""))).is_err(), "{missing}");
    }
    assert!(ask(&args(&ASK.replace("--recommend Grid", "--recommend Other"))).is_err());
}

// [queue.person-answers]
#[test]
fn an_image_pair_never_names_a_path_on_the_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sample.png");
    let input = || {
        let mut options = args(ASK);
        for flag in ["--before", "--after"] {
            options.extend([flag.into(), file.to_str().unwrap().to_owned()]);
        }
        ask(&options)
    };
    assert!(input().is_err());
    std::fs::write(&file, b"not a picture").unwrap();
    assert!(input().is_err());
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    const IMAGE: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGOQY2L9DwABjAElwhvFsgAAAABJRU5ErkJggg==";
    let bytes = STANDARD.decode(IMAGE).unwrap();
    std::fs::write(&file, bytes).unwrap();
    let Plan::Ask(body, None) = input().unwrap() else {
        panic!("expected a question");
    };
    assert!(!body.to_string().contains("sample.png"));
    assert_eq!(body["decision"]["comparison"]["before"], IMAGE);
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_len(2 * 1024 * 1024 + 1)
        .unwrap();
    assert!(input().is_err());
}

// [queue.person-answers]
#[tokio::test]
async fn a_request_for_evidence_cannot_exit_as_an_answer_or_time_out() {
    let opened = Timestamp::from_millis(1000);
    let response = json!({"id":"d", "updated": Timestamp::from_millis(1001),
        "requested_from":opened, "state":"open", "info_requested":true,
        "text":"Does this work at 80 columns?"});
    let settled = settle("d", Some(opened), Some(0), |_| async {
        Ok((200, response.to_string().into_bytes()))
    })
    .await
    .unwrap();
    assert_eq!(ask_exit(&settled), 6);
    assert_eq!(settled["text"], response["text"]);
    let changed = settle("d", Some(Timestamp::from_millis(999)), Some(0), |_| async {
        Ok((200, response.to_string().into_bytes()))
    })
    .await
    .unwrap();
    assert_eq!(ask_exit(&changed), 4);
}
