//! The people picker behind the `assign` keys: the listed issues or MRs/PRs it
//! acts on, who is assigned to them, and the change each one gets.
//!
//! A person is assigned to all of the rows, to some of them or to none. The
//! picker's [`Selector::selected_items`](crate::app::Selector) hold the people
//! every row gets, and [`PeoplePicker::is_mixed`] the ones each row keeps as it
//! has them. Everyone else is removed. People are listed as `@login`, and a
//! [`PickerRow`] holds bare logins.

use crate::tab::Tab;
use std::collections::HashSet;

/// What the picker's rows are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Assignable {
    Issue,
    Mr,
}

impl Assignable {
    pub fn tab(self) -> Tab {
        match self {
            Assignable::Issue => Tab::Issues,
            Assignable::Mr => Tab::MergeRequests,
        }
    }
}

/// One issue or MR/PR the picker acts on, with its assignees when it opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickerRow {
    /// The row's key in its list. In group scope two projects can share an
    /// iid, so nothing looks the row up by iid alone.
    pub key: (String, u64),
    pub project: String,
    pub assignees: Vec<String>,
}

/// What one row's update call adds and removes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssigneeChange {
    pub key: (String, u64),
    pub project: String,
    pub add: Vec<String>,
    pub remove: Vec<String>,
}

impl AssigneeChange {
    /// The change that takes this one back on a row assigned to `assigned`.
    /// Someone this change adds who is assigned already stays, and someone it
    /// removes who is not assigned is not added.
    pub fn undo(&self, assigned: &[String]) -> Self {
        Self {
            key: self.key.clone(),
            project: self.project.clone(),
            add: self
                .remove
                .iter()
                .filter(|login| assigned.contains(login))
                .cloned()
                .collect(),
            remove: self
                .add
                .iter()
                .filter(|login| !assigned.contains(login))
                .cloned()
                .collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeoplePicker {
    pub target: Assignable,
    rows: Vec<PickerRow>,
    /// The listed people left as each row has them.
    mixed: HashSet<String>,
}

fn listed(login: &str) -> String {
    format!("@{login}")
}

/// The login of a listed person or of a typed name, with or without `@`.
fn login(person: &str) -> &str {
    person.trim().trim_start_matches('@')
}

impl PeoplePicker {
    pub fn new(target: Assignable, rows: Vec<PickerRow>) -> Self {
        let mut picker = Self {
            target,
            rows,
            mixed: HashSet::new(),
        };
        picker.mixed = picker
            .assigned()
            .into_iter()
            .filter(|person| picker.starts_mixed(person))
            .collect();
        picker
    }

    pub fn row_keys(&self) -> Vec<(String, u64)> {
        self.rows.iter().map(|row| row.key.clone()).collect()
    }

    /// Each project of the rows once, in row order.
    pub fn projects(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.rows
            .iter()
            .filter(|row| seen.insert(row.project.as_str()))
            .map(|row| row.project.clone())
            .collect()
    }

    /// Everyone assigned to at least one row, in row order.
    fn assigned(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.rows
            .iter()
            .flat_map(|row| &row.assignees)
            .filter(|login| seen.insert(login.as_str()))
            .map(|login| listed(login))
            .collect()
    }

    /// How many rows `person` was assigned to when the picker opened.
    fn assigned_rows(&self, person: &str) -> usize {
        self.rows
            .iter()
            .filter(|row| row.assignees.iter().any(|name| name == login(person)))
            .count()
    }

    fn starts_mixed(&self, person: &str) -> bool {
        (1..self.rows.len()).contains(&self.assigned_rows(person))
    }

    /// The people assigned to every row.
    pub fn assigned_to_all(&self) -> HashSet<String> {
        self.assigned()
            .into_iter()
            .filter(|person| !self.starts_mixed(person))
            .collect()
    }

    pub fn is_mixed(&self, person: &str) -> bool {
        self.mixed.contains(person)
    }

    /// The assigned people, then `members` in the host's order. Someone
    /// assigned is listed even when `members` lacks them.
    pub fn people(&self, members: Vec<String>) -> Vec<String> {
        let mut people = self.assigned();
        let assigned: HashSet<String> = people.iter().cloned().collect();
        people.extend(
            members
                .into_iter()
                .filter(|member| !assigned.contains(member)),
        );
        people
    }

    /// Steps `person` to the next state, `on` being the people every row
    /// gets. Whoever started mixed goes mixed, on, off and back to mixed, so
    /// an accidental toggle can be taken back.
    pub fn toggle(&mut self, person: &str, on: &mut HashSet<String>) {
        if on.remove(person) {
            return;
        }
        let was_mixed = self.mixed.remove(person);
        if !was_mixed && self.starts_mixed(person) {
            self.mixed.insert(person.to_string());
        } else {
            on.insert(person.to_string());
        }
    }

    /// The change of every row that needs one, `on` being the people every row
    /// gets.
    pub fn changes(&self, on: &HashSet<String>) -> Vec<AssigneeChange> {
        let mut wanted: Vec<&str> = on.iter().map(|person| login(person)).collect();
        wanted.sort_unstable();
        self.rows
            .iter()
            .map(|row| AssigneeChange {
                key: row.key.clone(),
                project: row.project.clone(),
                add: wanted
                    .iter()
                    .filter(|name| !row.assignees.iter().any(|assigned| assigned == *name))
                    .map(|name| name.to_string())
                    .collect(),
                remove: row
                    .assignees
                    .iter()
                    .filter(|name| {
                        !wanted.contains(&name.as_str()) && !self.is_mixed(&listed(name))
                    })
                    .cloned()
                    .collect(),
            })
            .filter(|change| !change.add.is_empty() || !change.remove.is_empty())
            .collect()
    }
}

/// The people in every list of `members`, in the order of the first one.
pub fn members_of_all(members: Vec<Vec<String>>) -> Vec<String> {
    let mut lists = members.into_iter();
    let first = lists.next().unwrap_or_default();
    let others: Vec<HashSet<String>> = lists.map(|list| list.into_iter().collect()).collect();
    first
        .into_iter()
        .filter(|person| others.iter().all(|list| list.contains(person)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(iid: u64, assignees: &[&str]) -> PickerRow {
        PickerRow {
            key: (String::new(), iid),
            project: "g/p".to_string(),
            assignees: assignees.iter().map(|name| name.to_string()).collect(),
        }
    }

    fn picker(rows: Vec<PickerRow>) -> PeoplePicker {
        PeoplePicker::new(Assignable::Issue, rows)
    }

    /// The change of each row as `(iid, added, removed)`.
    fn changes(picker: &PeoplePicker, on: &HashSet<String>) -> Vec<(u64, String, String)> {
        picker
            .changes(on)
            .into_iter()
            .map(|change| (change.key.1, change.add.join(","), change.remove.join(",")))
            .collect()
    }

    fn change(iid: u64, add: &str, remove: &str) -> (u64, String, String) {
        (iid, add.to_string(), remove.to_string())
    }

    #[test]
    fn untouched_people_stay_as_each_row_has_them() {
        let picker = picker(vec![
            row(1, &["ann", "bob"]),
            row(2, &["ann"]),
            row(3, &["ann"]),
        ]);

        assert!(picker.changes(&picker.assigned_to_all()).is_empty());
    }

    #[test]
    fn picking_someone_new_leaves_a_mixed_person_alone() {
        let mut picker = picker(vec![row(1, &["bob"]), row(2, &[]), row(3, &[])]);
        let mut on = picker.assigned_to_all();

        picker.toggle("@carla", &mut on);

        assert_eq!(
            changes(&picker, &on),
            [
                change(1, "carla", ""),
                change(2, "carla", ""),
                change(3, "carla", "")
            ]
        );
    }

    #[test]
    fn a_mixed_person_cycles_through_on_and_off_back_to_mixed() {
        let mut picker = picker(vec![row(1, &["bob"]), row(2, &[])]);
        let mut on = picker.assigned_to_all();
        assert!(picker.is_mixed("@bob"));

        picker.toggle("@bob", &mut on);
        assert_eq!(changes(&picker, &on), [change(2, "bob", "")]);

        picker.toggle("@bob", &mut on);
        assert_eq!(changes(&picker, &on), [change(1, "", "bob")]);

        picker.toggle("@bob", &mut on);
        assert!(picker.is_mixed("@bob"));
        assert!(changes(&picker, &on).is_empty());
    }

    #[test]
    fn someone_on_every_row_toggles_off_and_on() {
        let mut picker = picker(vec![row(1, &["ann"]), row(2, &["ann"])]);
        let mut on = picker.assigned_to_all();

        picker.toggle("@ann", &mut on);
        assert_eq!(
            changes(&picker, &on),
            [change(1, "", "ann"), change(2, "", "ann")]
        );

        picker.toggle("@ann", &mut on);
        assert!(changes(&picker, &on).is_empty());
    }

    #[test]
    fn assigned_people_lead_the_list_and_need_no_membership() {
        let picker = picker(vec![row(1, &["zoe"]), row(2, &["gone"])]);
        let members = ["@ann", "@zoe", "@bob"].map(str::to_string).to_vec();

        assert_eq!(picker.people(members), ["@zoe", "@gone", "@ann", "@bob"]);
    }

    #[test]
    fn members_of_all_keeps_who_is_in_every_project() {
        let lists = vec![
            ["@ann", "@bob", "@carla"].map(str::to_string).to_vec(),
            ["@carla", "@ann"].map(str::to_string).to_vec(),
        ];

        assert_eq!(members_of_all(lists), ["@ann", "@carla"]);
    }
}
