# Submitting a questionnaire to SQLite

Questionnaire definitions remain JSON files. An in-memory response is created
from a validated definition; only a successful submission writes to SQLite.

```rust
use survey_core::{Answer, OptionId};
use survey_storage::Questionnaire;

let mut questionnaire = Questionnaire::from_json_file(
    "examples/questionnaires/all-types.json",
    "responses.sqlite",
)?;

for question in questionnaire.list_questions() {
    println!("{}: {}", question.id(), question.prompt());
}
questionnaire.fill("name", Answer::Text("Synthetic example".into()))?;
questionnaire.fill("role", Answer::SingleChoice(OptionId::new("student")?))?;
questionnaire.fill("consent", Answer::Boolean(true))?;
questionnaire.fill("date", Answer::Date("2026-12-29".parse()?))?;
questionnaire.fill("satisfaction", Answer::Rating(survey_core::RatingValue::Four))?;

let receipt = questionnaire.submit()?;
println!("Saved submission {}", receipt.id);
# Ok::<(), Box<dyn std::error::Error>>(())
```

Use `Questionnaire::new(survey, database_path)` when a validated core
`Survey` is already available. A new instance represents a new response.
Repeated fills replace valid prior answers; an invalid fill leaves the previous
answer untouched. Incomplete responses remain in memory, and required questions
must be answered before submission. Calling submit again on the same successfully
submitted instance returns its existing receipt; additional fills then fail.
A failed submission can be retried on that instance.

SQLite is created only after the whole response passes validation. The
`submissions` table has one row per response, with an integer ID, questionnaire
ID, SHA-256 of the deterministic core JSON export, Unix UTC milliseconds,
and a JSON object mapping stable question IDs to answer values.
Retain the matching definition file separately; it is not stored in SQLite.
Choices contain stable option IDs, multiple selections are arrays, dates are
ISO calendar date strings, ratings are integers 1–5, and true/false are JSON
booleans. Unfilled optional questions are absent from the object.
For example:

```sql
SELECT id, questionnaire_id, definition_sha256, submitted_at_ms, answers_json
FROM submissions ORDER BY id;
```

This first implementation stores original answer values, including phone, email
or free text if supplied. Use synthetic data until appropriate data security and
retention policies are defined. No draft, participant identity, telemetry or
question definitions are persisted. Duplicate-submit protection here applies
only to the same in-memory instance; no cross-process retry protocol is provided.
