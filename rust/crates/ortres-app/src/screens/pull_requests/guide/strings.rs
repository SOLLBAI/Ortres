//! Copy of the review guide (`apps/web/src/components/pullRequest/guide`).

pub const WRITING: &str = "Writing a review guide";
pub const NONE_YET: &str = "No review guide yet";
pub const NOT_WRITTEN: &str = "Could not write a review guide";
pub const WRITING_HINT: &str = "An agent is reading the change. A large one takes a few minutes. You can leave; you will be told when it is ready.";
pub const NONE_HINT: &str = "A guide is a tour of the change: stops through the code in reading order, with the calls only a maintainer can make.";
pub const FAILURE_HINT: &str =
    "Check the review guide model in Settings → Source control & issues.";
pub const WRITE: &str = "Write guide";
pub const TRY_AGAIN: &str = "Try again";
pub const READING: &str = "Reading the change...";
pub const REWRITE: &str = "Rewrite";
pub const REWRITING: &str = "Rewriting this guide. You will be told when the new one is ready.";
pub const STALE: &str = "Written before the latest push.";
pub const NOT_REWRITTEN: &str =
    "Could not rewrite this guide. Check the review guide model in Settings → Source control.";
pub const TECHNICAL_DETAILS: &str = "Technical details";
pub const NOT_STARTED: &str = "Could not start a review guide";
pub const READY: &str = "Review guide ready";
pub const FAILED: &str = "Review guide failed";
pub const LOADING: &str = "Loading";

pub const TOUR: &str = "Review tour";
pub const READ: &str = "{read} of {total} read";
pub const LOOK_CLOSELY: &str = "Look closely";
pub const NO_CODE: &str = "Context, no code";
pub const STOP: &str = "Stop {number} of {total}";
pub const STOP_READ: &str = "Stop {number}, read";
pub const PREVIOUS: &str = "Previous stop";
pub const NEXT: &str = "Next stop";
pub const NEXT_TITLE: &str = "Next: {title}";
pub const NO_STOPS: &str = "This change has no files to tour.";
pub const NOTES: &str = "Notes on this stop";
pub const ALSO: &str = "Also in this stop";
pub const FILES: &str = "Files in this stop";
pub const QUESTIONS: &str = "Questions to consider";
pub const FINISH: &str = "Finish review";

pub fn attention(kind: &str) -> &'static str {
    match kind {
        "tradeoff" => "A tradeoff to weigh",
        "contract" => "A contract to check",
        "product" => "A product call",
        "accessibility" => "An accessibility call",
        _ => "A risk to judge",
    }
}
