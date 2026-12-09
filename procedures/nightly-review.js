// nightly-review: every night, read the pull requests merged in the last
// day and the open seeds (.seeds/issues.jsonl, the project's only
// tracker), review each PR with a cheap model, and send one report to
// daffy-pm. Reads only: it opens, closes and merges nothing.
//
// Save it:   daffy proc add nightly-review procedures/nightly-review.js
// Grants:    daffy tools grant proc:nightly-review github.search_pull_requests
//            daffy tools grant proc:nightly-review github.pull_request_read
//            daffy tools grant proc:nightly-review github.get_file_contents
// Run once:  daffy proc run nightly-review --args '{"since":"2026-12-01"}' --wait
export const meta = {
  name: "nightly-review",
  description: "Review the PRs merged in the last day against the open seeds; report to daffy-pm.",
  trigger: {
    schedule: [{ cron: "0 3 * * *", tz: "America/Los_Angeles" }],
    agents: ["daffy-pm"],
  },
  limits: { timeout: "1h", cost: 3.0, parallel: 4, max_calls: 60 },
  on_lost: "resume",
  notify: { succeeded: ["agent:daffy-pm"], failed: ["operator"] },
};

const OWNER = "jayminwest";
const REPO = "daffy";
const SEEDS = ".seeds/issues.jsonl";
const MAX_PRS = 10;
const REVIEWER = "anthropic/claude-haiku-4.5";
const WRITER = "anthropic/claude-sonnet-5.5";
const PROVIDER = { provider: { upstream: "amazon-bedrock" } };

// A tool's answer as JSON: the gateway gives JSON when the tool has it,
// else its text.
function json(value) {
  if (typeof value !== "string") return value;
  try {
    return JSON.parse(value);
  } catch {
    return value;
  }
}

// The text of a file from github.get_file_contents, whatever form the
// answer has: the text, {content, encoding} or MCP content parts.
function fileText(value) {
  const v = json(value);
  if (typeof v === "string") return v;
  if (Array.isArray(v)) return v.map(fileText).join("");
  if (v && typeof v === "object") {
    if (v.resource) return fileText(v.resource);
    if (typeof v.text === "string") return v.text;
    if (typeof v.content === "string") return v.content;
    if (Array.isArray(v.content)) return fileText(v.content);
  }
  return "";
}

// The open and in-progress seeds, smallest fields only. A seed's last
// line in the file wins.
function openSeeds(text) {
  const byId = new Map();
  for (const line of text.split("\n")) {
    if (!line.trim()) continue;
    try {
      const s = JSON.parse(line);
      if (s.id) byId.set(s.id, s);
    } catch {
      // A line that is not JSON is not a seed.
    }
  }
  return [...byId.values()]
    .filter((s) => s.status === "open" || s.status === "in_progress")
    .map((s) => ({ id: s.id, title: s.title, status: s.status, priority: s.priority, type: s.type }));
}

function day(ms) {
  return new Date(ms).toISOString().slice(0, 10);
}

export default async function (input) {
  const args = input.args ?? {};
  // The run clock: the same on every pass.
  const since = args.since ?? day(Date.now() - 24 * 60 * 60 * 1000);

  const [found, seedsFile] = await Promise.all([
    execute("github.search_pull_requests", {
      query: "repo:" + OWNER + "/" + REPO + " is:pr is:merged merged:>=" + since,
      sort: "updated",
      order: "desc",
      perPage: 30,
    }),
    execute("github.get_file_contents", { owner: OWNER, repo: REPO, path: SEEDS }),
  ]);

  const merged = await step("merged", () => {
    const v = json(found);
    const items = Array.isArray(v) ? v : (v && v.items) || [];
    return items.map((p) => ({
      number: p.number,
      title: p.title,
      author: p.user && p.user.login,
      url: p.html_url,
      body: (p.body || "").slice(0, 2000),
    }));
  });
  const seeds = await step("open-seeds", () => openSeeds(fileText(seedsFile)));

  if (merged.length === 0) {
    return { since, reviewed: 0, open_seeds: seeds.length, report: "No pull request merged since " + since + "." };
  }

  const picked = merged.slice(0, MAX_PRS);
  const reviews = await Promise.all(
    picked.map(async (pr) => {
      try {
        const r = await agent({
          label: "pr-" + pr.number,
          model: REVIEWER,
          harness: PROVIDER,
          tools: ["codemode", "search_tools"],
          context: {
            identity:
              "You review one merged pull request of Daffy, a Rust runtime for fleets of durable agents. " +
              "Read the diff before you judge. Report only what you saw in the diff. Be brief.",
          },
          prompt:
            "Review merged pull request #" + pr.number + " of " + OWNER + "/" + REPO + ".\n" +
            "Title: " + pr.title + "\nDescription:\n" + pr.body + "\n\n" +
            "Read it with codemode: github.pull_request_read with " +
            JSON.stringify({ method: "get_diff", owner: OWNER, repo: REPO, pullNumber: pr.number }) +
            " (method get_files lists the files).\n\n" +
            "Answer in this form, at most 200 words:\n" +
            "RISK: none | low | medium | high\n" +
            "WHAT: one sentence on what changed.\n" +
            "FINDINGS: each bug, missing test or contract change with no spec or ARCHITECTURE.md update, " +
            "one per line as file:line: problem. Write none if there is none.\n" +
            "SEEDS: each seed id (daffy-xxxxxx) the title, description or commits name. Write none if there is none.",
        });
        return { number: pr.number, title: pr.title, url: pr.url, review: r.text, cost: r.cost };
      } catch (e) {
        return { number: pr.number, title: pr.title, url: pr.url, error: e.code + ": " + e.message };
      }
    }),
  );

  const summary = await agent({
    label: "report",
    model: WRITER,
    harness: PROVIDER,
    tools: [],
    context: {
      identity:
        "You write the nightly review of Daffy for its project manager, the agent daffy-pm. " +
        "Use only the reviews and seeds you are given. Plain text, no preamble.",
    },
    prompt:
      "Pull requests merged since " + since + ", each with a reviewer's notes:\n" +
      JSON.stringify(reviews) + "\n\n" +
      "The open and in-progress seeds (the tracker):\n" + JSON.stringify(seeds) + "\n\n" +
      "Write the report, at most 400 words:\n" +
      "1. NEEDS ACTION: each medium or high risk finding, with its PR number. Write none if there is none.\n" +
      "2. SEEDS TO CLOSE: each open seed that a merged PR appears to finish, with the PR number and why.\n" +
      "3. SEEDS TO FILE: each finding that no open seed covers, as a one-line title.\n" +
      "4. MERGED: one line per PR: number, title, risk.\n" +
      "Name a review that failed as failed; do not guess its content.",
  });

  return {
    since,
    reviewed: reviews.length,
    skipped: merged.length - picked.length,
    failed: reviews.filter((r) => r.error).map((r) => r.number),
    open_seeds: seeds.length,
    report: summary.text,
  };
}
