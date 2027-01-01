use serde_json::Value;

use crate::js_text::{is_js_space, js_trim};
use crate::team_runtime::mentions::{USER, starting_name};

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_boundary(text: &str, byte_position: usize) -> bool {
    let before = text[..byte_position].chars().next_back().unwrap_or('\0');
    let after = text[byte_position..].chars().next().unwrap_or('\0');
    is_word(before) != is_word(after)
}

fn starts_with_word_boundary(text: &str, word: &str) -> bool {
    text.strip_prefix(word)
        .is_some_and(|_| is_boundary(text, word.len()))
}

fn normalize_team_work(task: &str) -> String {
    let mut out = String::new();
    let mut in_space = false;
    for c in js_trim(task).chars() {
        if is_js_space(c) {
            if !in_space {
                out.push(' ');
                in_space = true;
            }
        } else {
            out.push(c);
            in_space = false;
        }
    }
    out.to_lowercase()
}

/// The board card a task names to take part in (`card #5`), or `None` when it names none.
/// Written apart from issue numbers (`#565`), which say nothing about who does the work.
pub fn card_reference(text: &str) -> Option<u64> {
    let lower = text.to_ascii_lowercase();
    lower.match_indices("card").find_map(|(position, word)| {
        if lower[..position].chars().next_back().is_some_and(is_word) {
            return None;
        }
        let after = skip_js_spaces(&lower[position + word.len()..]).strip_prefix('#')?;
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if !(1..=6).contains(&digits) || after[digits..].chars().next().is_some_and(is_word) {
            return None;
        }
        after[..digits].parse().ok()
    })
}

/// The card a task is on: its number on the board, or the card its text names.
pub fn task_card_number(title: &str, card: Option<u64>) -> Option<u64> {
    card.or_else(|| card_reference(title))
}

/// The card a queue key names (`card #12`, `#12`), or `None` for a key the manager made up.
pub fn card_of_key(key: &str) -> Option<u64> {
    let key = js_trim(key).to_ascii_lowercase();
    let named = key
        .strip_prefix("card")
        .map_or(key.as_str(), skip_js_spaces);
    let digits = named.strip_prefix('#')?;
    let all_digits = (1..=6).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit());
    all_digits.then(|| digits.parse().ok()).flatten()
}

/// What `cardWork` and `cardHolders` read of a task on a card.
pub trait CardTask {
    fn title(&self) -> &str;
    fn agent_id(&self) -> &str;
    fn assigned_by(&self) -> Option<&str>;
    fn takeover(&self) -> bool;
}

/// How the app opens the turns that tell an agent of replies, of cards in To do or of a stopped run.
fn opens_as_wake(title: &str) -> bool {
    let Some(heading) = title.strip_prefix('[') else {
        return false;
    };
    let plain = [
        "New replies to you",
        "Everyone you asked has replied",
        "Nobody in the team is working",
    ];
    if plain.iter().any(|start| heading.starts_with(start)) {
        return true;
    }
    let Some(named) = heading.strip_prefix('@') else {
        return false;
    };
    let line = named
        .split(['\n', '\r', '\u{2028}', '\u{2029}'])
        .next()
        .unwrap_or_default();
    [
        " stopped before finishing",
        " answered your message in the team chat",
        " mentioned you in the team chat",
    ]
    .iter()
    .any(|what| line.match_indices(what).any(|(at, _)| at > 0))
}

/// Whether a turn only tells its agent something (a wake, a take-over), so it is work on no card.
fn only_informs<T: CardTask>(task: &T) -> bool {
    task.assigned_by().is_none() && (task.takeover() || opens_as_wake(task.title()))
}

/// The tasks on a card that decide where it stands, what it is called and who holds it.
pub fn card_work<'a, T: CardTask>(on_card: &[&'a T]) -> Vec<&'a T> {
    let work: Vec<&T> = on_card
        .iter()
        .copied()
        .filter(|task| !only_informs(*task))
        .collect();
    if work.is_empty() {
        on_card.to_vec()
    } else {
        work
    }
}

/// The tasks that say who has a card, for taking it back or off the board.
pub fn card_holders<'a, T: CardTask>(on_card: &[&'a T], manager_id: Option<&str>) -> Vec<&'a T> {
    let work = card_work(on_card);
    let others: Vec<&T> = work
        .iter()
        .copied()
        .filter(|task| task.assigned_by().is_some() || Some(task.agent_id()) != manager_id)
        .collect();
    if others.is_empty() { work } else { others }
}

/// The short id a team chat message is shown with to agents (`m4f2a9c`).
pub fn team_message_ref(message_id: &str) -> String {
    let kept: Vec<char> = message_id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    let end: String = kept[kept.len().saturating_sub(6)..].iter().collect();
    format!("m{}", end.to_ascii_lowercase())
}

/// The message a `reply` names, matched with or without its `#`; `None` when none or several do.
pub fn find_team_message_by_ref<'a>(
    ids: impl IntoIterator<Item = &'a str>,
    reference: &str,
) -> Option<&'a str> {
    let trimmed = js_trim(reference);
    let wanted = trimmed.strip_prefix('#').unwrap_or(trimmed).to_lowercase();
    if wanted.is_empty() {
        return None;
    }
    let mut found = ids.into_iter().filter(|id| team_message_ref(id) == wanted);
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// One `@name: what to do` line of a `team_send` message, as a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendTask {
    pub to: String,
    pub task: String,
}

/// `SEND_TASK_LINE`: the name and the rest of an `@name: what to do` line.
fn send_task_line(line: &str) -> Option<(&str, &str)> {
    let blank = |c: char| c == ' ' || c == '\t';
    let line = line.trim_start_matches(blank);
    let line = line.strip_prefix(['-', '*']).unwrap_or(line);
    let named = line.trim_start_matches(blank).strip_prefix('@')?;
    let (name, rest) = named.split_once(':')?;
    let length = name.encode_utf16().count();
    if !(1..=80).contains(&length) || name.contains('@') {
        return None;
    }
    let rest = rest.trim_start_matches(blank);
    let starts_with_text = rest.chars().next().is_some_and(|c| !is_js_space(c));
    (starts_with_text && !rest.contains(['\r', '\u{2028}', '\u{2029}'])).then_some((name, rest))
}

/// What a `team_send` message hands out: one task per `@name: what to do` line, and the other lines
/// as a brief every task shares.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SendLines {
    pub brief: String,
    pub tasks: Vec<SendTask>,
    /// The lines for a member the same call gives a board card: that card's message.
    pub card_lines: Vec<SendTask>,
}

/// `teamSendLineTasks`: a line for a member the same call gives a board card is that card's
/// message, not a second task. `cards` are `(card, to)` pairs. With the team's names in `roster`,
/// what follows the longest name that fits is part of the work: `@Kilo Code 1 #4185: done`.
pub fn team_send_lines(message: &str, cards: &[(u64, &str)], roster: &[&str]) -> SendLines {
    let mut lines = Vec::new();
    let mut rest: Vec<&str> = Vec::new();
    let mut fence = false;
    for line in message.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let start = line.trim_start_matches(is_js_space);
        if start.starts_with("```") || start.starts_with("~~~") {
            fence = !fence;
        }
        let found = if fence { None } else { send_task_line(line) };
        match found {
            Some((name, work)) => {
                let to = js_trim(name);
                match starting_name(to, roster) {
                    Some((index, after)) => {
                        let after = js_trim(after);
                        let between = if after.is_empty() { "" } else { ": " };
                        let work = format!("{after}{between}{}", js_trim(work));
                        lines.push((js_trim(roster[index]).to_owned(), work));
                    }
                    None if to.is_empty()
                        || to.eq_ignore_ascii_case("all")
                        || (!roster.is_empty() && to.eq_ignore_ascii_case(USER))
                        || (!roster.is_empty() && to.contains('/')) =>
                    {
                        rest.push(line);
                    }
                    None => lines.push((to.to_owned(), js_trim(work).to_owned())),
                }
            }
            None => rest.push(line),
        }
    }
    let mut brief = rest.join("\n");
    while brief.contains("\n\n\n") {
        brief = brief.replace("\n\n\n", "\n\n");
    }
    let brief = js_trim(&brief).to_owned();
    let plain = |name: &str| {
        let name = js_trim(name);
        js_trim(name.strip_prefix('@').unwrap_or(name)).to_lowercase()
    };
    let on_card = |line: &SendTask| {
        let to = plain(&line.to);
        let mut given = cards
            .iter()
            .filter(|(_, name)| plain(name) == to)
            .peekable();
        if given.peek().is_none() {
            return false;
        }
        let named = card_reference(line.task.split('\n').next().unwrap_or_default());
        named.is_none_or(|named| given.any(|(card, _)| *card == named))
    };
    let (card_lines, tasks) = lines
        .into_iter()
        .map(|(to, line)| {
            let task = if brief.is_empty() {
                line
            } else {
                format!("{line}\n\n{brief}")
            };
            SendTask { to, task }
        })
        .partition(on_card);
    SendLines {
        brief,
        tasks,
        card_lines,
    }
}

/// The tasks in a `team_send` message.
pub fn team_send_tasks(message: &str) -> Vec<SendTask> {
    team_send_lines(message, &[], &[]).tasks
}

/// The tasks a `team_send`'s lines hand out besides its board cards.
pub fn team_send_line_tasks(
    message: &str,
    cards: &[(u64, &str)],
    roster: &[&str],
) -> Vec<SendTask> {
    team_send_lines(message, cards, roster).tasks
}

/// The `#123` numbers a text names, without those of pull requests.
fn issue_numbers(text: &str) -> Vec<&str> {
    text.match_indices('#')
        .filter_map(|(at, _)| {
            let after = &text[at + 1..];
            let digits = after.bytes().take_while(u8::is_ascii_digit).count();
            let ends = after[digits..].chars().next().is_none_or(|c| !is_word(c));
            let before = text[..at]
                .trim_end_matches(is_js_space)
                .to_ascii_lowercase();
            let of_pull_request = ["pr", "prs", "pull request", "pull requests"]
                .into_iter()
                .filter_map(|word| before.strip_suffix(word))
                .any(|rest| rest.chars().next_back().is_none_or(|c| !is_word(c)));
            ((1..=6).contains(&digits) && ends && !of_pull_request).then(|| &after[..digits])
        })
        .collect()
}

/// `namesOtherWork`: whether a message asks for work other than an existing card's: the first issue
/// or card it names is not the card's own, nor one in the first line of the card that names an
/// issue. "Continue" names nothing.
pub fn names_other_work(message: &str, title: &str, card: Option<u64>) -> bool {
    let is_card = |number: &str| card.is_some() && number.parse().ok() == card;
    let Some(wanted) = issue_numbers(message).first().copied() else {
        return false;
    };
    if is_card(wanted) {
        return false;
    }
    title
        .split('\n')
        .map(|line| {
            let mut numbers = issue_numbers(line);
            numbers.retain(|number| !is_card(number));
            numbers
        })
        .find(|numbers| !numbers.is_empty())
        .is_some_and(|own| !own.contains(&wanted))
}

/// Whether new work is on the card an existing task is on, so a second member is not handed a card
/// one already holds. Only an explicit `card #N` counts.
pub fn same_card_work(title: &str, card: Option<u64>, work: &str) -> bool {
    let named = card_reference(work);
    named.is_some() && named == task_card_number(title, card)
}

/// Whether two pieces of new work name the same card.
pub fn same_team_work(left: &str, right: &str) -> bool {
    let card = card_reference(left);
    card.is_some() && card == card_reference(right)
}

/// The first issue number a task names (`#565`), or `None` when it names none.
pub fn primary_issue_reference(task: &str) -> Option<String> {
    for (byte_position, character) in task.char_indices() {
        if character != '#' {
            continue;
        }
        let preceded_ok = match task[..byte_position].chars().next_back() {
            None => true,
            Some(before) => !is_word(before) && before != '&',
        };
        if !preceded_ok {
            continue;
        }
        let after = &task[byte_position + 1..];
        let digit_count = after.bytes().take_while(u8::is_ascii_digit).count();
        if digit_count == 0 {
            continue;
        }
        let take = digit_count.min(7);
        let digits = &after[..take];
        let digits_end = byte_position + 1 + take;
        if is_boundary(task, digits_end) {
            return Some(digits.to_owned());
        }
    }
    None
}

/// Whether a member is busy for a hand-off: a running request, or a queued/running task of its own.
pub fn member_has_work_out(doc: &Value, agent_id: &str) -> bool {
    let group_requests = doc
        .get("groupRequests")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let requests_running = group_requests.iter().any(|request| {
        request.get("status").and_then(Value::as_str) == Some("running")
            && request.get("agentId").and_then(Value::as_str) == Some(agent_id)
    });
    if requests_running {
        return true;
    }
    let tasks = doc
        .get("tasks")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    tasks.iter().any(|task| {
        task.get("agentId").and_then(Value::as_str) == Some(agent_id)
            && matches!(
                task.get("status").and_then(Value::as_str),
                Some("queued" | "running")
            )
    })
}

/// The provider instance and model a member runs on, as one comparable key.
pub fn team_member_model_key(provider_instance_id: &str, model: &str) -> String {
    format!("{provider_instance_id}\u{0}{model}")
}

/// Whether the queue skips a member whose latest team request failed on the model it still runs.
/// The hold lifts when the model or provider changes.
pub fn member_held_after_failure(
    group_requests: &[Value],
    id: &str,
    provider_instance_id: &str,
    model: &str,
) -> bool {
    let mut latest: Option<&Value> = None;
    let mut latest_at = "";
    for request in group_requests {
        if request.get("agentId").and_then(Value::as_str) != Some(id) {
            continue;
        }
        let at = request
            .get("createdAt")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if latest.is_none() || at >= latest_at {
            latest = Some(request);
            latest_at = at;
        }
    }
    latest.is_some_and(|latest| {
        latest.get("status").and_then(Value::as_str) == Some("failed")
            && latest.get("failedOn").and_then(Value::as_str)
                == Some(team_member_model_key(provider_instance_id, model).as_str())
    })
}

fn skip_js_spaces(text: &str) -> &str {
    text.trim_start_matches(is_js_space)
}

fn starts_with_spaces(text: &str) -> bool {
    text.chars().next().is_some_and(is_js_space)
}

fn contains_new_work_after_cancel(text: &str) -> bool {
    const CONJUNCTIONS: [&str; 4] = ["and", "then", "rồi", "sau đó"];
    const COMMANDS: [&str; 7] = ["start", "begin", "run", "do", "write", "fix", "make"];
    for conjunction in CONJUNCTIONS {
        for (position, _) in text.match_indices(conjunction) {
            if !is_boundary(text, position) {
                continue;
            }
            let word_end = position + conjunction.len();
            if !is_boundary(text, word_end) {
                continue;
            }
            let after_word = &text[word_end..];
            if !starts_with_spaces(after_word) {
                continue;
            }
            let after_spaces = skip_js_spaces(after_word);
            let next_position = text.len() - after_spaces.len();
            for command in COMMANDS {
                if after_spaces.starts_with(command)
                    && is_boundary(text, next_position + command.len())
                {
                    return true;
                }
            }
        }
    }
    false
}

fn starts_with_word_after_spaces(text: &str, first_word: &str, second_words: &[&str]) -> bool {
    let Some(rest) = text.strip_prefix(first_word) else {
        return false;
    };
    if !starts_with_spaces(rest) {
        return false;
    }
    let after_spaces = skip_js_spaces(rest);
    let position = text.len() - after_spaces.len();
    second_words
        .iter()
        .any(|word| after_spaces.starts_with(word) && is_boundary(text, position + word.len()))
}

fn starts_with_optional_please_verb(text: &str) -> bool {
    let after_please = if let Some(rest) = text.strip_prefix("please")
        && starts_with_spaces(rest)
    {
        Some(skip_js_spaces(rest))
    } else {
        None
    };
    let candidate = after_please.unwrap_or(text);
    ["ignore", "skip", "drop"]
        .iter()
        .any(|verb| candidate.strip_prefix(verb).is_some_and(starts_with_spaces))
}

fn contains_bounded_word(text: &str, words: &[&str]) -> bool {
    words.iter().any(|word| {
        text.match_indices(word).any(|(position, _)| {
            is_boundary(text, position) && is_boundary(text, position + word.len())
        })
    })
}

fn contains_skip_phrase_without_dot(text: &str) -> bool {
    const VERBS: [&str; 4] = ["bỏ qua", "bo qua", "skip", "ignore"];
    const TARGETS: [&str; 8] = ["task", "issue", "work", "job", "này", "nay", "this", "that"];
    for verb in VERBS {
        for (position, _) in text.match_indices(verb) {
            if !is_boundary(text, position) {
                continue;
            }
            let after_word = &text[position + verb.len()..];
            if !starts_with_spaces(after_word) {
                continue;
            }
            let after_spaces = skip_js_spaces(after_word);
            let target_position = text.len() - after_spaces.len();
            for target in TARGETS {
                if after_spaces.starts_with(target)
                    && is_boundary(text, target_position + target.len())
                    && !after_spaces[target.len()..].contains('.')
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Whether a task only tells a member to stop work they already have.
pub fn is_cancel_only_task(task: &str) -> bool {
    let normalized = normalize_team_work(task);
    let without_punctuation = normalized.trim_end_matches(['.', '!', '?', '…']);
    let text = js_trim(without_punctuation);
    if text.is_empty() {
        return false;
    }
    if contains_new_work_after_cancel(text) {
        return false;
    }
    if ["hủy", "huỷ", "huy"]
        .iter()
        .any(|word| starts_with_word_boundary(text, word))
    {
        return true;
    }
    if ["cancel", "stop", "abort", "halt"]
        .iter()
        .any(|word| starts_with_word_boundary(text, word))
    {
        return true;
    }
    if ["bỏ qua", "bo qua"]
        .iter()
        .any(|word| starts_with_word_boundary(text, word))
    {
        return true;
    }
    if ["đừng", "dung"].iter().any(|word| {
        starts_with_word_after_spaces(
            text,
            word,
            &["làm", "lam", "chạy", "chay", "tiếp tục", "tiep tuc"],
        )
    }) {
        return true;
    }
    if ["do not", "don't", "never"].iter().any(|word| {
        starts_with_word_after_spaces(text, word, &["run", "start", "continue", "work on", "do"])
    }) {
        return true;
    }
    if starts_with_optional_please_verb(text)
        && contains_bounded_word(text, &["task", "issue", "work", "job"])
    {
        return true;
    }
    if contains_skip_phrase_without_dot(text) {
        return true;
    }
    false
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn reads_a_card_only_where_the_work_names_it_never_an_issue_number() {
        assert_eq!(card_reference("Review card #5: the login fix"), Some(5));
        assert_eq!(card_reference("CARD#12 again"), Some(12));
        assert_eq!(card_reference("Fix GitHub issue #565"), None);
        assert_eq!(card_reference("discard #5"), None);
    }

    #[test]
    fn matches_only_work_naming_the_same_card() {
        assert!(same_team_work("card #5: dark theme", "Continue card #5"));
        assert!(!same_team_work("Fix issue #565", "Continue issue #565"));
        assert!(!same_team_work("Build UI variant A", "Build UI variant A"));
        assert!(same_card_work("Fix the login", Some(5), "Review card #5"));
        assert!(!same_card_work("Fix the login", Some(4), "Review card #5"));
    }

    #[test]
    fn never_matches_empty_work() {
        assert!(!same_team_work("", ""));
        assert!(!same_team_work("  ", "#1"));
    }

    #[test]
    fn finds_the_primary_issue_reference() {
        assert_eq!(
            primary_issue_reference("Fix #565 and #12"),
            Some("565".to_owned())
        );
        assert_eq!(primary_issue_reference("#7 first"), Some("7".to_owned()));
        assert_eq!(primary_issue_reference("(#99)"), Some("99".to_owned()));
        assert_eq!(
            primary_issue_reference("x #1234567 y"),
            Some("1234567".to_owned())
        );
        assert_eq!(primary_issue_reference("é#5"), Some("5".to_owned()));
        assert_eq!(primary_issue_reference("#0"), Some("0".to_owned()));
        assert_eq!(primary_issue_reference("a#12"), None);
        assert_eq!(primary_issue_reference("a&#12;"), None);
        assert_eq!(primary_issue_reference("#12345678"), None);
        assert_eq!(primary_issue_reference("_#5"), None);
        assert_eq!(primary_issue_reference("#5a"), None);
    }

    #[test]
    fn reports_whether_a_member_has_work_out() {
        let doc = json!({
            "groupRequests": [
                {"agentId": "a", "status": "running"},
                {"agentId": "b", "status": "done"}
            ],
            "tasks": [
                {"agentId": "c", "status": "queued"},
                {"agentId": "d", "status": "done"},
                {"agentId": "e", "status": "running"}
            ]
        });
        assert!(member_has_work_out(&doc, "a"));
        assert!(!member_has_work_out(&doc, "b"));
        assert!(member_has_work_out(&doc, "c"));
        assert!(!member_has_work_out(&doc, "d"));
        assert!(member_has_work_out(&doc, "e"));
        assert!(!member_has_work_out(&json!({"tasks": []}), "a"));
    }

    #[test]
    fn recognises_cancel_only_tasks() {
        let cancel_only = [
            "cancel",
            "Cancel the build.",
            "stop!!!",
            "abort now",
            "halt",
            "hủy",
            "Huy",
            "Hủy task",
            "Hủy rồi chạy lại",
            "bỏ qua task này",
            "bo qua",
            "đừng làm nữa",
            "dung chay",
            "do not run it",
            "don't continue",
            "never do this",
            "please ignore this task",
            "drop that issue",
            "Fix the bug, skip this task",
            "fix bug then skip this",
            "skip that",
            "Cancel…",
        ];
        for task in cancel_only {
            assert!(is_cancel_only_task(task), "{task:?}");
        }
    }

    #[test]
    fn queues_tasks_that_ask_for_new_work() {
        let not_cancel_only = [
            "cancel and fix it",
            "cancel the old job and start the new one",
            "stop, then run tests",
            "huỷ",
            "skip the lint",
            "ignore everything",
            "stopwatch feature",
            "   ",
            "…",
            "cancelled the run",
            "fix it rồi start",
            "ignore this. then fix",
            "skip this task. then fix it",
        ];
        for task in not_cancel_only {
            assert!(!is_cancel_only_task(task), "{task:?}");
        }
    }
}
