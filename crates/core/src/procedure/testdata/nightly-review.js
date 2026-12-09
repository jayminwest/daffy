// nightly-review.js
export const meta = {
  name: "nightly-review",
  description: "Review yesterday's merged PRs and report to daffy-pm.",
  trigger: { schedule: [{ cron: "0 3 * * *", tz: "America/Los_Angeles" }] },
  limits: { timeout: "1h", cost: 2.0 },
  on_lost: "resume",
  notify: { failed: ["operator"], succeeded: ["agent:daffy-pm"] },
};

export default async function (input) {
  const prs = await execute("github.list_pull_requests", { owner: "o", repo: "r", state: "closed" });
  const merged = await step("merged", () => prs.filter((p) => p.merged_at));
  const review = await agent({
    prompt: "Review these PRs for risk:\n" + JSON.stringify(merged),
    model: "anthropic/claude-sonnet-5",
    tools: ["codemode", "search_tools"],
    context: { identity: "You review merged pull requests. Be brief." },
  });
  return { reviewed: merged.length, report: review.text };
}
