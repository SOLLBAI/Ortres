//! Whom a team member may hand work to and whom it may write to. `team_send` refuses by it in the
//! call, and the end of a turn checks by it again, so the two cannot disagree.

use std::collections::HashSet;

use crate::js_text::js_trim;
use crate::team_runtime::mentions::{mentioned_names, mentions_user};
use crate::team_runtime::text::{at_names, plain_name};
use crate::team_work::team_send_lines;

/// How many steps the search for the longest path takes before it settles for what it found.
const MOST_STEPS: u32 = 20_000;

#[derive(Clone, Copy, Debug)]
pub struct Link<'a> {
    pub source: &'a str,
    pub target: &'a str,
    pub kind: &'a str,
}

impl Link<'_> {
    /// Whether work goes along this link from one member to the other. Members that talk do so both
    /// ways, and a "reports to" link hands nothing out.
    pub fn hands(&self, from: &str, to: &str) -> bool {
        match self.kind {
            "result" => false,
            "communication" => self.joins(from, to),
            _ => self.source == from && self.target == to,
        }
    }

    pub fn joins(&self, one: &str, other: &str) -> bool {
        (self.source == one && self.target == other) || (self.source == other && self.target == one)
    }
}

/// One member's place in its team, while it works on a task.
#[derive(Clone, Debug, Default)]
pub struct Reach<'a> {
    pub member: &'a str,
    pub manager: Option<&'a str>,
    /// Everyone in the team as `(id, name)`.
    pub members: Vec<(&'a str, &'a str)>,
    pub links: Vec<Link<'a>>,
    /// Whoever gave it the task it works on, and those further up.
    pub above: Vec<&'a str>,
}

impl<'a> Reach<'a> {
    pub fn is_manager(&self) -> bool {
        self.manager == Some(self.member)
    }

    pub fn can_hand_to(&self, id: &str) -> bool {
        self.always(id) || self.links.iter().any(|link| link.hands(self.member, id))
    }

    pub fn can_tell(&self, id: &str) -> bool {
        self.always(id) || self.links.iter().any(|link| link.joins(self.member, id))
    }

    /// Whether a line for `name` is a report to the manager instead of work.
    pub fn is_report(&self, name: &str) -> bool {
        !self.is_manager() && self.manager.is_some() && self.named(name) == self.manager
    }

    fn always(&self, id: &str) -> bool {
        id != self.member
            && (self.is_manager() || self.manager == Some(id) || self.above.contains(&id))
    }

    fn named(&self, name: &str) -> Option<&'a str> {
        let name = plain_name(name);
        self.members
            .iter()
            .rfind(|(_, member)| plain_name(member) == name)
            .map(|(id, _)| *id)
    }

    fn names_where(&self, reached: impl Fn(&str) -> bool) -> String {
        let (manager, others): (Vec<_>, Vec<_>) = self
            .members
            .iter()
            .filter(|(id, _)| *id != self.member && reached(id))
            .partition(|(id, _)| self.manager == Some(*id));
        let others = at_names(others.iter().map(|(_, name)| js_trim(name)));
        let manager = manager
            .first()
            .map(|(_, name)| format!("@{} (the manager)", js_trim(name)));
        match (others.is_empty(), manager) {
            (false, Some(manager)) => format!("{others} and {manager}"),
            (false, None) => others,
            (true, Some(manager)) => manager,
            (true, None) => "nobody".into(),
        }
    }

    /// What a member hears that writes to the user.
    pub fn user_refusal(&self) -> String {
        let manager = self.manager.map(|id| js_trim(self.name_of(id)));
        match manager {
            Some(manager) => format!(
                "Not sent: only the team manager can write to the user. Send your question to @{manager}."
            ),
            None => "Not sent: only a team manager can write to the user, and this team has none. Put your question in your answer.".into(),
        }
    }

    /// Why a `team_send` with this message and these members for its board cards does not go out.
    pub fn refusal(&self, message: &str, cards: &[(u64, &str)]) -> Option<String> {
        let roster: Vec<&str> = self.members.iter().map(|(_, name)| *name).collect();
        if !self.is_manager() && mentions_user(message, &roster) {
            return Some(self.user_refusal());
        }
        let sent = team_send_lines(message, cards, &roster);
        let again = "Nothing was posted; send it again to one of them.";
        let mut unknown: Vec<&str> = Vec::new();
        let mut unlinked: Vec<&str> = Vec::new();
        let lines = sent.tasks.iter().map(|line| line.to.as_str());
        for to in lines.chain(cards.iter().map(|(_, to)| *to)) {
            match self.named(to) {
                None => once(&mut unknown, js_trim(to.trim_start_matches('@'))),
                Some(id) if id == self.member => {
                    return Some(format!(
                        "Not sent: you cannot hand work to yourself. You can hand work to: {}. {again}",
                        self.names_where(|id| self.can_hand_to(id))
                    ));
                }
                Some(id) if !self.can_hand_to(id) => once(&mut unlinked, self.name_of(id)),
                Some(_) => {}
            }
        }
        if !unknown.is_empty() {
            return Some(format!(
                "Not sent: no team member is named {}. Write the name exactly as in the roster. You can hand work to: {}. {again}",
                at_names(unknown),
                self.names_where(|id| self.can_hand_to(id))
            ));
        }
        if !unlinked.is_empty() {
            return Some(format!(
                "Not sent: the team workflow has no link that lets you hand work to {}. You can hand work to: {}. {again}",
                at_names(unlinked),
                self.names_where(|id| self.can_hand_to(id))
            ));
        }
        let said = if sent.tasks.is_empty() {
            message
        } else {
            &sent.brief
        };
        for index in mentioned_names(said, &roster) {
            let (id, name) = self.members[index];
            if id != self.member && !self.can_tell(id) {
                once(&mut unlinked, name);
            }
        }
        (!unlinked.is_empty()).then(|| {
            format!(
                "Not sent: you are not linked to {} in the team workflow. You can reach: {}. {again}",
                at_names(unlinked),
                self.names_where(|id| self.can_tell(id))
            )
        })
    }

    fn name_of(&self, id: &str) -> &'a str {
        self.members
            .iter()
            .find(|(member, _)| *member == id)
            .map_or("", |(_, name)| *name)
    }
}

fn once<'a>(list: &mut Vec<&'a str>, name: &'a str) {
    if !list.contains(&name) {
        list.push(name);
    }
}

/// How many hand-offs the longest way through a team's links takes without coming back.
pub fn longest_path(links: &[Link]) -> u64 {
    fn walk<'a>(
        at: &'a str,
        links: &[Link<'a>],
        seen: &mut HashSet<&'a str>,
        steps: &mut u32,
    ) -> u64 {
        let mut longest = 0;
        for link in links {
            *steps += 1;
            if *steps > MOST_STEPS {
                break;
            }
            if link.source == at && seen.insert(link.target) {
                longest = longest.max(1 + walk(link.target, links, seen, steps));
                seen.remove(link.target);
            }
        }
        longest
    }
    let links: Vec<Link> = links
        .iter()
        .copied()
        .filter(|link| link.kind != "result" && link.kind != "communication")
        .collect();
    let starts: HashSet<&str> = links.iter().map(|link| link.source).collect();
    let mut steps = 0;
    starts
        .into_iter()
        .map(|start| walk(start, &links, &mut HashSet::from([start]), &mut steps))
        .max()
        .unwrap_or(0)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn link<'a>(source: &'a str, target: &'a str) -> Link<'a> {
        Link {
            source,
            target,
            kind: "delegation",
        }
    }

    /// `a` is linked to Kilo Code 1 and 3, not to 2 and 10.
    fn reach() -> Reach<'static> {
        Reach {
            member: "a",
            manager: Some("m"),
            members: vec![
                ("m", "Manager"),
                ("a", "Ana"),
                ("1", "Kilo Code 1"),
                ("2", "Kilo Code 2"),
                ("3", "Kilo Code 3"),
                ("10", "Kilo Code 10"),
            ],
            links: vec![link("a", "1"), link("a", "3"), link("2", "a")],
            above: Vec::new(),
        }
    }

    #[test]
    fn refuses_work_for_a_member_no_link_leads_to_and_names_the_others() {
        let refused = reach().refusal("@Kilo Code 2: test it", &[]).unwrap();
        assert!(refused.contains("hand work to @Kilo Code 2."), "{refused}");
        assert!(
            refused.contains("@Kilo Code 1, @Kilo Code 3 and @Manager (the manager)"),
            "{refused}"
        );
        // One wrong member keeps the whole call back.
        let both = "@Kilo Code 1: test it\n@Kilo Code 2: test it too";
        assert!(reach().refusal(both, &[]).is_some());
        assert!(reach().refusal("Go.", &[(5, "Kilo Code 2")]).is_some());
        assert_eq!(reach().refusal("Go.", &[(5, "@kilo code 3")]), None);
    }

    #[test]
    fn only_the_manager_writes_to_the_user() {
        let refused = "Not sent: only the team manager can write to the user. Send your question to @Manager.";
        for message in ["@user which branch?", "@User: which branch?"] {
            assert_eq!(reach().refusal(message, &[]).as_deref(), Some(refused));
        }
        assert_eq!(reach().refusal("Set `@user` in the config", &[]), None);
        assert_eq!(reach().refusal("Bump @user/pkg to 2.0", &[]), None);
        let mut reach = reach();
        reach.member = "m";
        assert_eq!(reach.refusal("@user: which branch?", &[]), None);
        // A member that already has the name keeps it.
        reach.member = "a";
        reach.members.push(("u", "User"));
        reach.links.push(link("a", "u"));
        assert_eq!(reach.refusal("@user: test it", &[]), None);
    }

    #[test]
    fn a_mention_goes_along_a_link_either_way() {
        assert_eq!(reach().refusal("@Kilo Code 2 which branch?", &[]), None);
        let refused = reach().refusal("@Kilo Code 10 which branch?", &[]).unwrap();
        assert!(
            refused.contains("not linked to @Kilo Code 10 in"),
            "{refused}"
        );
        assert_eq!(reach().refusal("Bump @types/node for @Ana", &[]), None);
    }

    #[test]
    fn the_manager_and_whoever_gave_the_task_are_always_reached() {
        let mut reach = reach();
        assert_eq!(reach.refusal("@Manager: done", &[]), None);
        reach.above = vec!["10"];
        assert_eq!(reach.refusal("@Kilo Code 10: fix the cause", &[]), None);
        reach.member = "m";
        assert_eq!(reach.refusal("@Kilo Code 2: go\n@Ana: go", &[]), None);
    }

    #[test]
    fn reads_a_name_by_the_roster() {
        let message = "@Kilo Code 1 #4185 Settings: done";
        assert_eq!(reach().refusal(message, &[]), None);
        let roster = ["Kilo Code 1", "Kilo Code 10"];
        let sent = team_send_lines(message, &[], &roster);
        assert_eq!(sent.tasks[0].to, "Kilo Code 1");
        assert_eq!(sent.tasks[0].task, "#4185 Settings: done");
        let sent = team_send_lines("@Kilo Code 10: go", &[], &roster);
        assert_eq!(sent.tasks[0].to, "Kilo Code 10");
        let refused = reach().refusal("@Kilo Code 7: go", &[]).unwrap();
        assert!(refused.contains("no team member is named @Kilo Code 7."));
        assert!(
            reach()
                .refusal("@Ana: go", &[])
                .unwrap()
                .contains("yourself")
        );
    }

    #[test]
    fn the_longest_path_leaves_loops_out() {
        assert_eq!(longest_path(&[]), 0);
        let links = [
            link("m", "a"),
            link("a", "b"),
            link("b", "a"),
            link("b", "c"),
        ];
        assert_eq!(longest_path(&links), 3);
    }
}
