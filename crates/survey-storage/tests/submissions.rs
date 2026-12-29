use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use survey_core::{Answer, AnswerError, OptionId, RatingValue, import_json};
use survey_storage::{Questionnaire, SubmissionError};

const FIXTURE: &str = include_str!("../../../examples/questionnaires/all-types.json");
static NEXT: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let unique = format!(
            "survey-submissions-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(unique);
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn db(&self) -> PathBuf {
        self.0.join("responses.sqlite")
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open(db: &std::path::Path) -> Questionnaire {
    Questionnaire::new(import_json(FIXTURE).unwrap(), db).unwrap()
}

fn fill_required(q: &mut Questionnaire) {
    q.fill("name", Answer::Text("测试".into())).unwrap();
    q.fill(
        "role",
        Answer::SingleChoice(OptionId::new("researcher").unwrap()),
    )
    .unwrap();
    q.fill("consent", Answer::Boolean(false)).unwrap();
    q.fill("date", Answer::Date("2026-12-29".parse().unwrap()))
        .unwrap();
    q.fill("satisfaction", Answer::Rating(RatingValue::One))
        .unwrap();
}

fn count(db: &std::path::Path) -> i64 {
    Connection::open(db)
        .unwrap()
        .query_row("SELECT count(*) FROM submissions", [], |row| row.get(0))
        .unwrap()
}

#[test]
fn all_eight_question_types_store_exactly_one_row_on_submit() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let definition = scratch.0.join("definition.json");
    fs::write(&definition, FIXTURE).unwrap();
    let mut q = Questionnaire::from_json_file(&definition, &db).unwrap();
    assert_eq!(q.list_questions().len(), 8);
    assert_eq!(q.list_questions()[0].id().as_str(), "name");
    assert!(!db.exists());
    fill_required(&mut q);
    q.fill(
        "tools",
        Answer::MultipleChoice(vec![
            OptionId::new("stata").unwrap(),
            OptionId::new("r").unwrap(),
        ]),
    )
    .unwrap();
    q.fill("phone", Answer::Text("+15550100123".into()))
        .unwrap();
    q.fill("email", Answer::Text("synthetic@example.invalid".into()))
        .unwrap();
    assert!(!db.exists());

    let receipt = q.submit().unwrap();
    let (id, questionnaire_id, hash, timestamp, encoded): (i64, String, String, i64, String) = Connection::open(&db).unwrap().query_row(
        "SELECT id, questionnaire_id, definition_sha256, submitted_at_ms, answers_json FROM submissions", [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
    ).unwrap();
    assert_eq!(receipt.id, id);
    assert_eq!(receipt.submitted_at_ms, timestamp);
    assert_eq!(questionnaire_id, "experiment-001");
    assert_eq!(hash, q.definition_sha256());
    assert_eq!(hash.len(), 64);
    assert!(hash.bytes().all(|c| c.is_ascii_hexdigit()));
    assert!(timestamp > 0);
    assert_eq!(
        serde_json::from_str::<Value>(&encoded).unwrap(),
        json!({
            "name":"测试",
            "role":"researcher",
            "tools":["stata","r"],
            "consent":false,
            "phone":"+15550100123",
            "email":"synthetic@example.invalid",
            "date":"2026-12-29",
            "satisfaction":1
        })
    );
    assert_eq!(count(&db), 1);
}

#[test]
fn incomplete_and_invalid_fills_never_write_and_do_not_erase_valid_answers() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let mut q = open(&db);
    assert!(
        matches!(q.submit(), Err(SubmissionError::InvalidAnswer { question_id, error: AnswerError::Required }) if question_id.as_str()=="name")
    );
    assert!(!db.exists());
    fill_required(&mut q);
    assert!(matches!(
        q.fill("not-a-question", Answer::Boolean(true)),
        Err(SubmissionError::UnknownQuestion(_))
    ));
    assert!(matches!(
        q.fill(
            "role",
            Answer::SingleChoice(OptionId::new("unknown").unwrap())
        ),
        Err(SubmissionError::InvalidAnswer {
            error: AnswerError::UnknownOption(_),
            ..
        })
    ));
    assert!(matches!(
        q.fill("name", Answer::Boolean(true)),
        Err(SubmissionError::InvalidAnswer {
            error: AnswerError::WrongType { .. },
            ..
        })
    ));
    assert!(matches!(
        q.fill("name", Answer::Text(" ".into())),
        Err(SubmissionError::InvalidAnswer {
            error: AnswerError::Required,
            ..
        })
    ));
    assert!(matches!(
        q.fill("phone", Answer::Text("not a number".into())),
        Err(SubmissionError::InvalidAnswer {
            error: AnswerError::InvalidPhone,
            ..
        })
    ));
    assert!(matches!(
        q.fill("email", Answer::Text("not an email".into())),
        Err(SubmissionError::InvalidAnswer {
            error: AnswerError::InvalidEmail,
            ..
        })
    ));
    assert!(matches!(
        q.fill(
            "tools",
            Answer::MultipleChoice(vec![
                OptionId::new("r").unwrap(),
                OptionId::new("r").unwrap()
            ])
        ),
        Err(SubmissionError::InvalidAnswer {
            error: AnswerError::DuplicateSelectedOption(_),
            ..
        })
    ));
    assert!(!db.exists());
    q.fill("name", Answer::Text("最终答案".into())).unwrap();
    q.submit().unwrap();
    let raw: String = Connection::open(&db)
        .unwrap()
        .query_row("SELECT answers_json FROM submissions", [], |row| row.get(0))
        .unwrap();
    let value: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        value,
        json!({"name":"最终答案","role":"researcher","consent":false,"date":"2026-12-29","satisfaction":1})
    );
}

#[test]
fn duplicate_submit_is_idempotent_in_same_instance_and_later_fills_fail() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let mut q = open(&db);
    fill_required(&mut q);
    let first = q.submit().unwrap();
    assert_eq!(q.submit().unwrap(), first);
    assert!(matches!(
        q.fill("consent", Answer::Boolean(true)),
        Err(SubmissionError::AlreadySubmitted)
    ));
    assert_eq!(count(&db), 1);
    let mut second = open(&db);
    assert!(second.submit().is_err());
    assert_eq!(count(&db), 1);
    fill_required(&mut second);
    let other = second.submit().unwrap();
    assert_ne!(first.id, other.id);
    assert_eq!(count(&db), 2);
    assert_eq!(q.submit().unwrap(), first);
}

#[test]
fn database_failure_does_not_freeze_or_claim_success_and_can_retry() {
    let scratch = Scratch::new();
    let dir = scratch.0.join("missing-parent");
    let db = dir.join("responses.sqlite");
    let mut q = open(&db);
    fill_required(&mut q);
    assert!(matches!(q.submit(), Err(SubmissionError::Database(_))));
    assert!(!db.exists());
    q.fill("name", Answer::Text("retry".into())).unwrap();
    fs::create_dir(&dir).unwrap();
    let receipt = q.submit().unwrap();
    assert!(receipt.id > 0);
    assert_eq!(count(&db), 1);
}

#[test]
fn definition_hash_is_semantic_and_order_sensitive() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let q = open(&db);
    let mut wire: Value = serde_json::from_str(FIXTURE).unwrap();
    let reformatted = Questionnaire::new(
        import_json(&serde_json::to_string(&wire).unwrap()).unwrap(),
        &db,
    )
    .unwrap();
    assert_eq!(q.definition_sha256(), reformatted.definition_sha256());
    wire["questions"][1]["kind"]["options"]
        .as_array_mut()
        .unwrap()
        .reverse();
    let reordered = Questionnaire::new(import_json(&wire.to_string()).unwrap(), &db).unwrap();
    assert_ne!(q.definition_sha256(), reordered.definition_sha256());
    assert!(!db.exists());
}

#[test]
fn initialization_rejects_invalid_definition_and_nonpersistent_database() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let definition = scratch.0.join("bad.json");
    fs::write(&definition, "not a JSON definition").unwrap();
    assert!(matches!(
        Questionnaire::from_json_file(definition, &db),
        Err(SubmissionError::Definition(_))
    ));
    for path in ["", ":memory:", "file::memory:"] {
        assert!(matches!(
            Questionnaire::new(import_json(FIXTURE).unwrap(), path),
            Err(SubmissionError::InvalidDatabasePath)
        ));
    }
    assert!(!db.exists());
}
