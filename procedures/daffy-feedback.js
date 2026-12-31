// daffy-feedback: receive operator feedback posted by the dashboard's
// built-in Feedback button/modal (via fleetd POST /feedback) and wake
// daffy-pm with the structured report (page/route, category, version badge,
// operator, message). Primarily for UI fixes.
//
// Save it:   daffy proc add daffy-feedback procedures/daffy-feedback.js
// Token:     daffy proc token add daffy-feedback
export const meta = {
  name: "daffy-feedback",
  description: "Receive dashboard UI feedback submissions and notify daffy-pm.",
  trigger: { url: true, agents: ["daffy-pm"] },
  limits: { timeout: "5m", cost: 0.1, parallel: 4, max_calls: 1, queue_max: 20 },
  on_lost: "resume",
  notify: { succeeded: ["agent:daffy-pm"], failed: ["operator"] },
};

function parseBody(value) {
  if (typeof value !== "string") return value;
  try {
    return JSON.parse(value);
  } catch {
    return { message: value };
  }
}

function clean(value, fallback) {
  if (value === undefined || value === null) return fallback;
  const text = String(value).trim();
  return text.length > 0 ? text : fallback;
}

export default async function (input) {
  const raw = input.body !== undefined ? parseBody(input.body) : input.args;
  const data = raw && typeof raw === "object" ? raw : {};
  const message = clean(data.message, "");
  if (!message) throw new Error("feedback message is empty");
  const page = clean(data.page, "/");
  const category = clean(data.category, "ui");
  const version = clean(data.version, "unknown");
  const operator = clean(data.operator, "operator");
  const submittedAt = clean(data.submitted_at, "");

  const summary = [
    "[UI feedback] category=" + category + " page=" + page + " version=" + version,
    "from=" + operator + (submittedAt ? " at=" + submittedAt : ""),
    "",
    message,
  ].join("\n");

  return {
    summary,
    page,
    category,
    version,
    operator,
    submitted_at: submittedAt,
    message,
  };
}
