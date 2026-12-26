import { expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import "~/index.css";

import { render } from "../../../test/render";
import { RuleAddedCard } from "./RuleAddedCard";

it("undoes or edits the rule it announces, and says when the rule is gone", async () => {
  const onEdit = vi.fn();
  const onRemove = vi.fn();
  await using screen = await render(
    <>
      <RuleAddedCard
        text="@Lead added a rule: Run the tests"
        ruleId="r1"
        rules={{ list: [{ id: "r1", text: "Run the tests" }], onEdit, onRemove }}
      />
      <RuleAddedCard
        text="@Lead added a rule: Old"
        ruleId="gone"
        rules={{ list: [], onEdit, onRemove }}
      />
    </>,
  );
  await userEvent.click(screen.getByRole("button", { name: "Edit" }));
  expect(onEdit).toHaveBeenCalledExactlyOnceWith("r1");
  await userEvent.click(screen.getByRole("button", { name: "Undo" }));
  expect(onRemove).toHaveBeenCalledExactlyOnceWith("r1");
  await expect.element(screen.getByText("Removed")).toBeVisible();
});

it("puts a removed rule back, and says so once it is", async () => {
  const onRestore = vi.fn();
  const card = (list: ReadonlyArray<{ id: string; text: string }>) => (
    <RuleAddedCard
      text="@Lead removed a rule: Run the tests"
      ruleId="r1"
      was="Run the tests"
      rules={{ list, onRestore }}
    />
  );
  await using screen = await render(card([]));
  await userEvent.click(screen.getByRole("button", { name: "Undo" }));
  expect(onRestore).toHaveBeenCalledExactlyOnceWith({ id: "r1", text: "Run the tests" });
  await screen.rerender(card([{ id: "r1", text: "Run the tests" }]));
  await expect.element(screen.getByText("Undone")).toBeVisible();
});
