# Planning in fern

The plan is code. A comment is the last resort.

- A choice between things is an `enum`. Facts that travel together are a `struct`.
- A rule is a function: facts in, verdict out. Write the `match`, not a description of it.
- Every way to fail is a variant.
- "Only once", "never", "must not": make the type forbid it if it can.
- A comment says why, in one line. If it says what or how, turn it into code.
- An empty struct with a long comment is a decision nobody has written yet.
- A question stays in `open!`. Prefer a signature to a bare `decision`.
- Only the human decides. Ask one question at a time, with a recommendation.
- Match the human's comment style, and never delete their notes.
