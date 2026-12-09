// ci-failure: diagnose a failed CI run on main. One curl in
// .github/workflows/ci.yml (job `diagnose`) posts the run's facts to this
// procedure's trigger URL; the script reads the failed jobs' logs through
// the gateway, has one agent call find the cause, and sends the
// diagnosis to daffy-pm. Reads only: it opens, closes and reruns nothing.
//
// Save it:   daffy proc add ci-failure procedures/ci-failure.js
// Grants:    daffy tools grant proc:ci-failure github.get_job_logs
//            daffy tools grant proc:ci-failure github.get_file_contents
// Token:     daffy proc token add ci-failure   (the CI secret DAFFY_PROC_TOKEN)
// Run once:  daffy proc run ci-failure --args '{"repo":"<owner>/daffy","run_id":123,"sha":"<sha>"}' --wait
export const meta = {
  name: "ci-failure",
  description: "Diagnose a failed CI run on main from its job logs; report to daffy-pm.",
  trigger: { url: true, agents: ["daffy-pm"] },
  limits: { timeout: "30m", cost: 2.0, parallel: 2, max_calls: 20, queue_max: 5 },
  on_lost: "resume",
  notify: { succeeded: ["agent:daffy-pm"], failed: ["operator"] },
};

const DIAGNOSER = "anthropic/claude-opus-5.5";
const PROVIDER = { provider: { upstream: "amazon-bedrock" } };
// The tail of the failed jobs' logs the agent call gets, in characters.
const MAX_LOG = 40000;

function json(value) {
  if (typeof value !== "string") return value;
  try {
    return JSON.parse(value);
  } catch {
    return value;
  }
}

// The run's facts: the trigger URL's body (ci.yml's curl), or the args
// of a manual or agent run.
function facts(input) {
  const raw = input.body !== undefined ? json(input.body) : input.args;
  const f = raw && typeof raw === "object" ? raw : {};
  const repo = String(f.repo || "");
  const [owner, name] = repo.split("/");
  if (!owner || !name) throw new Error("repo must be <owner>/<repo>, got " + JSON.stringify(f.repo));
  const runId = Number(f.run_id);
  if (!Number.isInteger(runId) || runId <= 0) throw new Error("run_id must be a run number, got " + JSON.stringify(f.run_id));
  return {
    owner,
    repo: name,
    run_id: runId,
    attempt: Number(f.run_attempt) || 1,
    sha: String(f.sha || ""),
    ref: String(f.ref || ""),
    url: String(f.run_url || "https://github.com/" + repo + "/actions/runs/" + runId),
    jobs: f.jobs && typeof f.jobs === "object" ? f.jobs : {},
  };
}

// Log text from github.get_job_logs, whatever form the answer has.
function logText(value) {
  const v = json(value);
  if (typeof v === "string") return v;
  if (Array.isArray(v)) return v.map(logText).join("\n");
  if (v && typeof v === "object") {
    if (typeof v.logs_content === "string") return v.logs_content;
    if (Array.isArray(v.logs)) return v.logs.map(logText).join("\n");
    if (typeof v.text === "string") return v.text;
    if (typeof v.content === "string") return v.content;
    if (Array.isArray(v.content)) return logText(v.content);
    return JSON.stringify(v);
  }
  return "";
}

export default async function (input) {
  const run = await step("facts", () => facts(input));

  // The failed jobs' logs, if the gateway has the tool and the grant.
  // Without them the agent call reads the logs itself.
  let logs = "";
  let logError = "";
  try {
    logs = logText(
      await execute("github.get_job_logs", {
        owner: run.owner,
        repo: run.repo,
        run_id: run.run_id,
        failed_only: true,
        return_content: true,
        tail_lines: 300,
      }),
    );
  } catch (e) {
    logError = e.code + ": " + e.message;
  }
  const excerpt = await step("excerpt", () => logs.slice(-MAX_LOG));

  const diagnosis = await agent({
    label: "diagnose",
    model: DIAGNOSER,
    harness: PROVIDER,
    tools: ["codemode", "search_tools"],
    context: {
      identity:
        "You diagnose failed CI runs of Daffy, a Rust runtime for fleets of durable agents. " +
        "Its CI runs `cargo xtask check-all` (the gates) and `nix flake check` (NixOS VM tests). " +
        "Name the first real failure, not its echoes. Report only what the logs and the code show. Be brief.",
    },
    prompt:
      "CI run " + run.url + " (attempt " + run.attempt + ") of " + run.owner + "/" + run.repo +
      " failed on " + (run.ref || "main") + " at " + (run.sha || "an unknown commit") + ".\n" +
      "Job results: " + JSON.stringify(run.jobs) + "\n\n" +
      (excerpt
        ? "The tail of the failed jobs' logs:\n" + excerpt + "\n\n"
        : "The script could not read the logs (" + (logError || "empty") + "). " +
          "Find them with search_tools (GitHub Actions job logs) and codemode.\n\n") +
      "You may read files at the commit with codemode (github.get_file_contents).\n\n" +
      "Answer in this form, at most 250 words:\n" +
      "FAILED: the job and the gate or test that failed.\n" +
      "CAUSE: the first error, quoted from the log, and what it means.\n" +
      "KIND: code | flaky | infra | unknown\n" +
      "FIX: the change or the command that fixes it, or who should look.",
  });

  return {
    run_id: run.run_id,
    sha: run.sha,
    url: run.url,
    logs: excerpt ? "read" : "not read: " + (logError || "empty"),
    diagnosis: diagnosis.text,
  };
}
