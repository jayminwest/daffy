//! The idempotency key of a step (`core/step.md`): `<agent>/<epoch>/<step_id>`,
//! and of a gateway call inside it: `<agent>/<epoch>/<step_id>/<n>`.

use std::fmt;

use crate::Seq;

/// Identifies one step across every attempt and restart. A restore
/// increments `epoch`, so a key never repeats after `seq` resets.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IdemKey {
    agent: String,
    epoch: u64,
    step_id: Seq,
}

impl IdemKey {
    /// The key of step `step_id` of `agent` in `epoch`.
    #[must_use]
    pub fn step(agent: impl Into<String>, epoch: u64, step_id: Seq) -> Self {
        Self { agent: agent.into(), epoch, step_id }
    }

    /// The step this key identifies.
    #[must_use]
    pub fn step_id(&self) -> Seq {
        self.step_id
    }

    /// The key of gateway call `n` of this step (`core/codemode.md`, "Call
    /// key and number"): `gateway_calls.key`.
    #[must_use]
    pub fn call(&self, n: u32) -> String {
        format!("{self}/{n}")
    }
}

impl fmt::Display for IdemKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}/{}", self.agent, self.epoch, self.step_id.get())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_key_is_agent_epoch_step_id() {
        let key = IdemKey::step("pm", 2, Seq(41));
        assert_eq!(key.to_string(), "pm/2/41");
        assert_eq!(key.step_id(), Seq(41));
        assert_eq!(key.call(3), "pm/2/41/3");
    }
}
