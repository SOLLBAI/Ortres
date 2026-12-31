//! Copy of the reviewer and label pickers (`PullRequestReviewerPicker.tsx`,
//! `PullRequestLabelPicker.tsx`).

pub const REQUEST_REVIEW: &str = "Request a review";
pub const REQUEST_NOT_ALLOWED: &str =
    "Asking someone to review needs write access on this repository";
pub const SEARCH_PEOPLE: &str = "Search people with access";
pub const NOBODY: &str = "Nobody else has access to this repository.";
pub const NO_PERSON_MATCHES: &str = "Nobody with access matches that.";
pub const PEOPLE_NOT_READ: &str = "The people with access could not be read.";
pub const ALREADY_ASKED: &str = "Already asked";
pub const TEAM: &str = "team";
pub const MORE_PEOPLE: &str = "This repository has more people with access than are listed here. Ask for the rest on the host.";
pub const MORE_PEOPLE_SEARCH: &str =
    "This repository has more people with access than are listed here. Search to find them.";
pub const PEOPLE_SEARCH_FAILED: &str =
    "Only the people already listed are matched: the host search failed. {error}";
pub const MORE_PEOPLE_MATCH: &str =
    "More people match than the host returned. Keep typing to narrow it down.";
pub const NOT_ASKED: &str = "Could not ask {names} for a review";
pub const NOT_TAKEN_BACK: &str = "Could not take back the review request to {names}";
pub const ASK_REFUSED: &str = "The host refused it. Check that you have write access on this repository, and that they still have access to it.";

pub const CHANGE_LABELS: &str = "Change labels";
pub const LABELS_NOT_ALLOWED: &str = "Changing labels needs triage access on this repository";
pub const SEARCH_LABELS: &str = "Search labels";
pub const NO_LABELS: &str = "This repository has no labels.";
pub const NO_LABEL_MATCHES: &str = "No label matches that.";
pub const LABELS_NOT_READ: &str = "The labels could not be read.";
pub const APPLIED: &str = "Applied";
pub const MORE_LABELS: &str =
    "This repository has more labels than are listed here. Apply the rest on the host.";
pub const NOT_PUT_ON: &str = "Could not put {names} on";
pub const NOT_TAKEN_OFF: &str = "Could not take {names} off";
pub const LABELS_REFUSED: &str =
    "The host refused it. Check that you have triage access on this repository.";
pub const LOADING: &str = "Loading";
