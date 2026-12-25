use super::Usage;
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelRole {
    #[default]
    Primary,
    Auxiliary,
    Subagent,
}

impl ModelRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Auxiliary => "auxiliary",
            Self::Subagent => "subagent",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRouter {
    #[serde(default)]
    pub primary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auxiliary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<String>,
}

impl ModelRouter {
    pub fn new(
        primary: impl Into<String>,
        auxiliary: Option<String>,
        subagent: Option<String>,
    ) -> Self {
        let clean = |v: Option<String>| {
            v.map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        };
        Self {
            primary: primary.into().trim().to_owned(),
            auxiliary: clean(auxiliary),
            subagent: clean(subagent),
        }
    }

    /// Resolve the model for `role`, smoothly falling back to `primary` (or `fallback`) when unset.
    pub fn resolve<'a>(&'a self, role: ModelRole, fallback: &'a str) -> &'a str {
        let primary = if !self.primary.is_empty() {
            self.primary.as_str()
        } else {
            fallback
        };
        match role {
            ModelRole::Primary => primary,
            ModelRole::Auxiliary => self.auxiliary.as_deref().unwrap_or(primary),
            ModelRole::Subagent => self.subagent.as_deref().unwrap_or(primary),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleUsage {
    pub primary: Usage,
    pub auxiliary: Usage,
    pub subagent: Usage,
}

impl RoleUsage {
    pub fn add(&mut self, role: ModelRole, usage: Usage) {
        let slot = match role {
            ModelRole::Primary => &mut self.primary,
            ModelRole::Auxiliary => &mut self.auxiliary,
            ModelRole::Subagent => &mut self.subagent,
        };
        slot.accumulate(usage);
    }

    pub fn total(&self) -> Usage {
        let mut total = Usage::default();
        total.accumulate(self.primary);
        total.accumulate(self.auxiliary);
        total.accumulate(self.subagent);
        total
    }

    pub fn total_input_tokens(&self) -> u64 {
        self.total().input_tokens
    }

    pub fn total_tokens(&self) -> u64 {
        let t = self.total();
        t.input_tokens.saturating_add(t.output_tokens)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BudgetGuardrails {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_total_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_wall_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_subagent_calls: Option<u32>,
}

impl BudgetGuardrails {
    pub fn is_active(&self) -> bool {
        self.max_input_tokens.is_some()
            || self.max_total_tokens.is_some()
            || self.max_wall_seconds.is_some()
            || self.max_subagent_calls.is_some()
    }

    pub fn check(
        &self,
        role_usage: &RoleUsage,
        elapsed: Duration,
        subagent_calls: u32,
    ) -> Option<BudgetExceeded> {
        if let Some(limit) = self.max_input_tokens {
            let observed = role_usage.total_input_tokens();
            if observed >= limit {
                return Some(BudgetExceeded {
                    kind: "max_input_tokens",
                    limit,
                    observed,
                    role_usage: *role_usage,
                });
            }
        }
        if let Some(limit) = self.max_total_tokens {
            let observed = role_usage.total_tokens();
            if observed >= limit {
                return Some(BudgetExceeded {
                    kind: "max_total_tokens",
                    limit,
                    observed,
                    role_usage: *role_usage,
                });
            }
        }
        if let Some(limit) = self.max_wall_seconds {
            let observed = elapsed.as_secs();
            if elapsed >= Duration::from_secs(limit) {
                return Some(BudgetExceeded {
                    kind: "max_wall_seconds",
                    limit,
                    observed,
                    role_usage: *role_usage,
                });
            }
        }
        if let Some(limit) = self.max_subagent_calls
            && subagent_calls > limit
        {
            return Some(BudgetExceeded {
                kind: "max_subagent_calls",
                limit: u64::from(limit),
                observed: u64::from(subagent_calls),
                role_usage: *role_usage,
            });
        }
        None
    }

    pub fn check_subagent_slot(
        &self,
        role_usage: &RoleUsage,
        elapsed: Duration,
        next_subagent_calls: u32,
    ) -> Option<BudgetExceeded> {
        if let Some(limit) = self.max_subagent_calls
            && next_subagent_calls > limit
        {
            return Some(BudgetExceeded {
                kind: "max_subagent_calls",
                limit: u64::from(limit),
                observed: u64::from(next_subagent_calls),
                role_usage: *role_usage,
            });
        }
        self.check(role_usage, elapsed, next_subagent_calls.saturating_sub(1))
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BudgetExceeded {
    pub kind: &'static str,
    pub limit: u64,
    pub observed: u64,
    pub role_usage: RoleUsage,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn router_resolves_roles_and_falls_back_to_primary() {
        let router = ModelRouter::new(
            "primary-pro",
            Some("aux-mini".into()),
            Some("sub-fast".into()),
        );
        assert_eq!(router.resolve(ModelRole::Primary, "fb"), "primary-pro");
        assert_eq!(router.resolve(ModelRole::Auxiliary, "fb"), "aux-mini");
        assert_eq!(router.resolve(ModelRole::Subagent, "fb"), "sub-fast");

        let fallback_only = ModelRouter::new("primary-pro", None, Some("  ".into()));
        assert_eq!(
            fallback_only.resolve(ModelRole::Auxiliary, "fb"),
            "primary-pro"
        );
        assert_eq!(
            fallback_only.resolve(ModelRole::Subagent, "fb"),
            "primary-pro"
        );
    }

    #[test]
    fn budget_guardrails_detect_input_total_wall_and_subagent_limits() {
        let mut usage = RoleUsage::default();
        usage.add(
            ModelRole::Primary,
            Usage {
                input_tokens: 800,
                output_tokens: 200,
                cached_tokens: 400,
                cache_reported: true,
                cache_write_tokens: None,
            },
        );
        usage.add(
            ModelRole::Subagent,
            Usage {
                input_tokens: 300,
                output_tokens: 100,
                cached_tokens: 0,
                cache_reported: true,
                cache_write_tokens: None,
            },
        );
        assert_eq!(usage.total_input_tokens(), 1100);
        assert_eq!(usage.total_tokens(), 1400);

        let g = BudgetGuardrails {
            max_input_tokens: Some(1000),
            ..Default::default()
        };
        assert_eq!(
            g.check(&usage, Duration::from_secs(1), 0).unwrap().kind,
            "max_input_tokens"
        );

        let g_total = BudgetGuardrails {
            max_total_tokens: Some(1400),
            ..Default::default()
        };
        assert_eq!(
            g_total
                .check(&usage, Duration::from_secs(1), 0)
                .unwrap()
                .kind,
            "max_total_tokens"
        );

        let g_wall = BudgetGuardrails {
            max_wall_seconds: Some(5),
            ..Default::default()
        };
        assert!(g_wall.check(&usage, Duration::from_secs(4), 0).is_none());
        assert_eq!(
            g_wall
                .check(&usage, Duration::from_secs(5), 0)
                .unwrap()
                .kind,
            "max_wall_seconds"
        );

        let g_sub = BudgetGuardrails {
            max_subagent_calls: Some(2),
            ..Default::default()
        };
        assert!(
            g_sub
                .check_subagent_slot(&usage, Duration::from_secs(1), 2)
                .is_none()
        );
        assert_eq!(
            g_sub
                .check_subagent_slot(&usage, Duration::from_secs(1), 3)
                .unwrap()
                .kind,
            "max_subagent_calls"
        );
    }
}
