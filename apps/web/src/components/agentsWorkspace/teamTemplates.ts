import { msg } from "gt-react";

/**
 * Starting points for a new team, as plain data: every value lands in the create form, where it
 * can be edited. The first member is the manager. No template names a provider or model.
 * Instructions go to the agent, so they stay English.
 */
export interface TeamTemplate {
  readonly id: string;
  readonly name: string;
  readonly description: string;
  readonly members: ReadonlyArray<{
    readonly name: string;
    /** Left out for the manager, whose job title is "Manager". */
    readonly job?: string;
    readonly instructions: string;
  }>;
}

const coordinator = {
  name: msg("Coordinator"),
  instructions: "Plan the work, hand it to the others, and tell me when it is done.",
};

export const TEAM_TEMPLATES: ReadonlyArray<TeamTemplate> = [
  {
    id: "build",
    name: msg("Build team"),
    description: msg("Makes changes and checks them."),
    members: [
      coordinator,
      {
        name: msg("Builder"),
        job: msg("Does the work"),
        instructions: "Make the change that was asked for, and keep it small.",
      },
      {
        name: msg("Reviewer"),
        job: msg("Checks the work"),
        instructions: "Check the work for mistakes and say what needs fixing.",
      },
    ],
  },
  {
    id: "review",
    name: msg("Review team"),
    description: msg("Finds problems in work that already exists."),
    members: [
      coordinator,
      {
        name: msg("Reviewer"),
        job: msg("Checks the work"),
        instructions: "Read the work carefully. List each problem and why it matters.",
      },
      {
        name: msg("Tester"),
        job: msg("Tries it out"),
        instructions: "Try the work as a user would. Report what breaks and how to see it.",
      },
    ],
  },
  {
    id: "research",
    name: msg("Research team"),
    description: msg("Looks things up and writes them down."),
    members: [
      coordinator,
      {
        name: msg("Researcher"),
        job: msg("Finds the facts"),
        instructions: "Find the facts and say where each one comes from.",
      },
      {
        name: msg("Writer"),
        job: msg("Writes it up"),
        instructions: "Write the findings in plain, short words.",
      },
    ],
  },
];
