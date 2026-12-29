//! A small answer-and-submit facade over Survey's validated core model.
//! Definitions remain external; only completed submissions are stored.

use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    error::Error,
    fmt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use survey_core::{
    Answer, AnswerError, JsonError, Question, QuestionId, Survey, export_json, import_json_file,
};

/// A successfully committed SQLite submission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubmissionReceipt {
    pub id: i64,
    pub submitted_at_ms: i64,
}

/// A failed fill or submission; no failed action is reported as successful.
#[derive(Debug)]
pub enum SubmissionError {
    UnknownQuestion(String),
    InvalidAnswer {
        question_id: QuestionId,
        error: AnswerError,
    },
    AlreadySubmitted,
    InvalidDatabasePath,
    Definition(JsonError),
    Json(serde_json::Error),
    Database(rusqlite::Error),
    Clock,
}

impl fmt::Display for SubmissionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownQuestion(id) => write!(f, "unknown question ID: {id}"),
            Self::InvalidAnswer { question_id, error } => {
                write!(f, "question {question_id}: {error}")
            }
            Self::AlreadySubmitted => f.write_str("questionnaire already submitted"),
            Self::InvalidDatabasePath => f.write_str("a persistent SQLite file path is required"),
            Self::Definition(error) => write!(f, "questionnaire definition error: {error}"),
            Self::Json(error) => write!(f, "answer JSON encoding error: {error}"),
            Self::Database(error) => write!(f, "SQLite submission error: {error}"),
            Self::Clock => f.write_str("system time cannot be represented as Unix milliseconds"),
        }
    }
}

impl Error for SubmissionError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::InvalidAnswer { error, .. } => Some(error),
            Self::Definition(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::Database(error) => Some(error),
            _ => None,
        }
    }
}

impl From<JsonError> for SubmissionError {
    fn from(error: JsonError) -> Self {
        Self::Definition(error)
    }
}
impl From<serde_json::Error> for SubmissionError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}
impl From<rusqlite::Error> for SubmissionError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

/// One in-memory response to a validated questionnaire. Create another
/// instance to collect another response. Not Clone: retry submit on the same
/// instance instead of accidentally forking its pending answer state.
pub struct Questionnaire {
    survey: Survey,
    database: PathBuf,
    definition_sha256: String,
    answers: HashMap<QuestionId, Answer>,
    receipt: Option<SubmissionReceipt>,
}

impl Questionnaire {
    /// Initialize an empty response. This does not open or create a database.
    pub fn new(survey: Survey, database: impl AsRef<Path>) -> Result<Self, SubmissionError> {
        let database = database.as_ref();
        if database.as_os_str().is_empty()
            || database == Path::new(":memory:")
            || database.to_string_lossy().starts_with("file:")
        {
            return Err(SubmissionError::InvalidDatabasePath);
        }
        // Hash the deterministic core export, so reformatted equivalent source
        // JSON has the same fingerprint and question/option order still matters.
        let definition_sha256 = format!("{:x}", Sha256::digest(export_json(&survey)?.as_bytes()));
        Ok(Self {
            survey,
            database: database.to_owned(),
            definition_sha256,
            answers: HashMap::new(),
            receipt: None,
        })
    }

    /// Load a validated questionnaire from an external JSON definition file.
    /// No SQLite database is opened until a successful validation at submit.
    pub fn from_json_file(
        definition: impl AsRef<Path>,
        database: impl AsRef<Path>,
    ) -> Result<Self, SubmissionError> {
        Self::new(import_json_file(definition)?, database)
    }

    /// List questions in questionnaire display order.
    pub fn list_questions(&self) -> &[Question] {
        self.survey.questions()
    }

    /// SHA-256 of the exact UTF-8 bytes from the deterministic core JSON export.
    pub fn definition_sha256(&self) -> &str {
        &self.definition_sha256
    }

    /// Validate and set one answer by stable question ID. Replaces an existing
    /// answer only after validation succeeds; all answers remain in memory.
    pub fn fill(&mut self, question_id: &str, answer: Answer) -> Result<(), SubmissionError> {
        if self.receipt.is_some() {
            return Err(SubmissionError::AlreadySubmitted);
        }
        let question = self
            .survey
            .questions()
            .iter()
            .find(|q| q.id().as_str() == question_id)
            .ok_or_else(|| SubmissionError::UnknownQuestion(question_id.to_owned()))?;
        question.validate_answer(Some(&answer)).map_err(|error| {
            SubmissionError::InvalidAnswer {
                question_id: question.id().clone(),
                error,
            }
        })?;
        self.answers.insert(question.id().clone(), answer);
        Ok(())
    }

    /// Validate every question and insert exactly one completed submission.
    /// A repeat call on this same successfully submitted instance returns its
    /// original receipt without accessing SQLite. Failed submissions may be retried.
    pub fn submit(&mut self) -> Result<SubmissionReceipt, SubmissionError> {
        if let Some(receipt) = self.receipt {
            return Ok(receipt);
        }
        let mut object = Map::new();
        for question in self.survey.questions() {
            let answer = self.answers.get(question.id());
            question
                .validate_answer(answer)
                .map_err(|error| SubmissionError::InvalidAnswer {
                    question_id: question.id().clone(),
                    error,
                })?;
            if let Some(answer) = answer {
                object.insert(question.id().as_str().to_owned(), answer_value(answer));
            }
        }
        let answers_json = serde_json::to_string(&object)?;
        let submitted_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| SubmissionError::Clock)?
            .as_millis()
            .try_into()
            .map_err(|_| SubmissionError::Clock)?;

        let mut connection = Connection::open_with_flags(
            &self.database,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )?;
        let transaction = connection.transaction()?;
        transaction.execute_batch(
            "CREATE TABLE IF NOT EXISTS submissions (
                id INTEGER PRIMARY KEY,
                questionnaire_id TEXT NOT NULL,
                definition_sha256 TEXT NOT NULL CHECK(length(definition_sha256) = 64),
                submitted_at_ms INTEGER NOT NULL,
                answers_json TEXT NOT NULL CHECK(json_valid(answers_json) AND json_type(answers_json) = 'object')
            ) STRICT;",
        )?;
        transaction.execute(
            "INSERT INTO submissions (questionnaire_id, definition_sha256, submitted_at_ms, answers_json)
             VALUES (?1, ?2, ?3, ?4)",
            params![self.survey.id().as_str(), self.definition_sha256, submitted_at_ms, answers_json],
        )?;
        let receipt = SubmissionReceipt {
            id: transaction.last_insert_rowid(),
            submitted_at_ms,
        };
        transaction.commit()?;
        self.receipt = Some(receipt);
        Ok(receipt)
    }
}

fn answer_value(answer: &Answer) -> Value {
    match answer {
        Answer::Text(value) => Value::String(value.clone()),
        Answer::SingleChoice(id) => Value::String(id.as_str().to_owned()),
        Answer::MultipleChoice(ids) => Value::Array(
            ids.iter()
                .map(|id| Value::String(id.as_str().to_owned()))
                .collect(),
        ),
        Answer::Boolean(value) => Value::Bool(*value),
        Answer::Date(value) => Value::String(value.to_string()),
        Answer::Rating(value) => Value::from(value.value()),
    }
}
