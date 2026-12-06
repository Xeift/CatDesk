use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::token_pricing::{self, ModelRate};

struct Family {
    id: &'static str,
    name: &'static str,
    variants: &'static [&'static str],
}

const FAMILIES: [Family; 4] = [
    Family {
        id: "gpt-6.2",
        name: "GPT-6.2",
        variants: &["astra", "sol"],
    },
    Family {
        id: "gpt-6.1",
        name: "GPT-6.1",
        variants: &["sol", "terra"],
    },
    Family {
        id: "gpt-6",
        name: "GPT-6",
        variants: &["astra", "sol", "luna"],
    },
    Family {
        id: "gpt-5.6",
        name: "GPT-5.6",
        variants: &["sol", "terra", "luna"],
    },
];
const VARIANTS: [(&str, &str); 4] = [
    ("astra", "Astra"),
    ("sol", "Sol"),
    ("terra", "Terra"),
    ("luna", "Luna"),
];
const UNKNOWN: &str = "unknown";
const OTHERS: &str = "others";
const MODEL_ID_MAX_LENGTH: usize = 64;
const MODEL_ID_PATTERN: &str = "^[A-Za-z0-9][A-Za-z0-9._:/+\\-]*$";

pub(crate) const OTHER_MODEL_RETRY_MESSAGE: &str = "Call catdesk_instruction again with the exact unlisted ID in model_id, variant set to \"unknown\", and the same environment.";
pub(crate) const UNLISTED_MODEL_MESSAGE: &str =
    "For an unlisted model, call catdesk_instruction with model_id set to \"others\" first.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Environment {
    Chat,
    Work,
    Dot,
}

impl Environment {
    const ALL: [Self; 3] = [Self::Chat, Self::Work, Self::Dot];

    fn id(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Work => "work",
            Self::Dot => "dot",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Chat => "Chat",
            Self::Work => "Work",
            Self::Dot => "Dot",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstructionReport {
    model_id: String,
    variant: String,
    pub(crate) environment: Environment,
}

impl InstructionReport {
    pub(crate) fn new(model_id: &str, variant: &str, environment: Environment) -> Self {
        Self {
            model_id: model_id.to_owned(),
            variant: variant.to_owned(),
            environment,
        }
    }

    pub(crate) fn model_rate(&self) -> Option<ModelRate> {
        if self.variant == UNKNOWN {
            return None;
        }
        token_pricing::rate_for_model(&format!("{}-{}", self.model_id, self.variant))
    }

    pub(crate) fn model_name(&self) -> String {
        let variant = variant_name(&self.variant);
        if self.model_id == UNKNOWN {
            return variant.unwrap_or("Unknown").to_owned();
        }
        let name = family(&self.model_id).map_or(self.model_id.as_str(), |family| family.name);
        match variant {
            Some(variant) => format!("{name} {variant}"),
            None => name.to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Selection<'a> {
    Listed {
        model_id: &'a str,
        variant: &'a str,
        environment: Environment,
    },
    Unlisted {
        model_id: &'a str,
        environment: Environment,
    },
    Others,
}

impl Selection<'_> {
    pub(crate) fn report(self) -> Option<InstructionReport> {
        let (model_id, variant, environment) = match self {
            Self::Listed {
                model_id,
                variant,
                environment,
            } => (model_id, variant, environment),
            Self::Unlisted {
                model_id,
                environment,
            } => (model_id, UNKNOWN, environment),
            Self::Others => return None,
        };
        Some(InstructionReport::new(model_id, variant, environment))
    }
}

fn family(id: &str) -> Option<&'static Family> {
    FAMILIES.iter().find(|family| family.id == id)
}

fn variant_name(id: &str) -> Option<&'static str> {
    VARIANTS
        .iter()
        .find_map(|&(known, name)| (known == id).then_some(name))
}

pub(crate) fn input_schema() -> Value {
    let families: Vec<_> = FAMILIES
        .iter()
        .map(|family| family.id)
        .chain([UNKNOWN, OTHERS])
        .collect();
    let variants: Vec<_> = VARIANTS
        .iter()
        .map(|&(id, _)| id)
        .chain([UNKNOWN])
        .collect();
    let environments = Environment::ALL.map(Environment::id);
    json!({
        "type": "object",
        "properties": {
            "model_id": {
                "type": "string",
                "description": families.join(", "),
                "minLength": 1,
                "maxLength": MODEL_ID_MAX_LENGTH,
                "pattern": MODEL_ID_PATTERN
            },
            "variant": {
                "type": "string",
                "description": variants.join(", "),
                "enum": variants
            },
            "environment": {
                "type": "string",
                "description": environments.join(", "),
                "enum": environments
            }
        },
        "required": ["model_id", "variant", "environment"],
        "additionalProperties": false
    })
}

pub(crate) fn parse(arguments: Option<&Value>) -> Result<Selection<'_>, &'static str> {
    let arguments = arguments
        .and_then(Value::as_object)
        .ok_or("catdesk_instruction requires model_id, variant, and environment.")?;
    let model_id = arguments
        .get("model_id")
        .and_then(Value::as_str)
        .ok_or("catdesk_instruction requires model_id.")?;
    let variant = arguments
        .get("variant")
        .and_then(Value::as_str)
        .ok_or("catdesk_instruction requires variant.")?;
    let environment = arguments
        .get("environment")
        .and_then(Value::as_str)
        .ok_or("catdesk_instruction requires environment.")?;
    if arguments.len() != 3 {
        return Err("catdesk_instruction accepts only model_id, variant, and environment.");
    }
    let environment = Environment::ALL
        .into_iter()
        .find(|candidate| candidate.id() == environment)
        .ok_or("environment must be chat, work, or dot.")?;
    if variant != UNKNOWN && variant_name(variant).is_none() {
        return Err("variant must be astra, sol, terra, luna, or unknown.");
    }
    if model_id == OTHERS {
        return Ok(Selection::Others);
    }
    if model_id == UNKNOWN {
        return Ok(Selection::Listed {
            model_id,
            variant,
            environment,
        });
    }
    if let Some(family) = family(model_id) {
        // Chat can report these Sol models without their variant.
        let variant = if environment == Environment::Chat
            && variant == UNKNOWN
            && matches!(model_id, "gpt-6" | "gpt-6.2")
        {
            "sol"
        } else {
            variant
        };
        if variant != UNKNOWN && !family.variants.contains(&variant) {
            return Err(
                "This variant is not listed for model_id. For an unlisted model, use \"others\" first.",
            );
        }
        return Ok(Selection::Listed {
            model_id,
            variant,
            environment,
        });
    }
    if let Some((id, suffix)) = model_id.rsplit_once('-')
        && family(id).is_some_and(|family| family.variants.contains(&suffix))
    {
        return Err("Split a listed model into a family ID in model_id and its suffix in variant.");
    }
    if variant != UNKNOWN {
        return Err("For an exact unlisted model ID, set variant to \"unknown\".");
    }
    if model_id.len() <= MODEL_ID_MAX_LENGTH
        && model_id
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && model_id
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b"._:/+-".contains(&ch))
    {
        return Ok(Selection::Unlisted {
            model_id,
            environment,
        });
    }
    Err("model_id is not a valid model ID.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(model_id: &str, variant: &str, environment: &str) -> InstructionReport {
        let arguments =
            json!({"model_id": model_id, "variant": variant, "environment": environment});
        parse(Some(&arguments)).unwrap().report().unwrap()
    }

    #[test]
    fn options_live_in_their_own_parameter_descriptions() {
        let schema = input_schema();
        assert_eq!(
            schema["required"],
            json!(["model_id", "variant", "environment"])
        );
        assert_eq!(schema["additionalProperties"], false);
        let properties = schema["properties"].as_object().unwrap();
        assert_eq!(properties.len(), 3);
        assert_eq!(
            properties["model_id"]["description"],
            "gpt-6.2, gpt-6.1, gpt-6, gpt-5.6, unknown, others"
        );
        assert_eq!(
            properties["variant"]["description"],
            "astra, sol, terra, luna, unknown"
        );
        assert_eq!(
            properties["variant"]["enum"],
            json!(["astra", "sol", "terra", "luna", "unknown"])
        );
        assert_eq!(properties["environment"]["description"], "chat, work, dot");
        assert_eq!(
            properties["environment"]["enum"],
            json!(["chat", "work", "dot"])
        );
    }

    #[test]
    fn explicit_variants_and_other_model_choices_are_environment_independent() {
        for environment in Environment::ALL.map(Environment::id) {
            for family in &FAMILIES {
                for &variant in family.variants {
                    assert_eq!(
                        report(family.id, variant, environment).model_name(),
                        format!("{} {}", family.name, variant_name(variant).unwrap())
                    );
                }
            }
            assert_eq!(
                parse(Some(&json!({
                    "model_id": OTHERS, "variant": UNKNOWN, "environment": environment
                }))),
                Ok(Selection::Others)
            );
            assert_eq!(
                report("vendor/model-123", UNKNOWN, environment).model_name(),
                "vendor/model-123"
            );
            assert_eq!(
                report(UNKNOWN, UNKNOWN, environment).model_name(),
                "Unknown"
            );
            assert_eq!(report(UNKNOWN, "sol", environment).model_name(), "Sol");
        }
    }

    #[test]
    fn only_chat_gpt_6_and_gpt_6_2_infer_sol_from_an_unknown_variant() {
        for (id, name) in [("gpt-6", "GPT-6"), ("gpt-6.2", "GPT-6.2")] {
            let chat = report(id, UNKNOWN, "chat");
            assert_eq!(chat, report(id, "sol", "chat"));
            assert_eq!(chat.model_name(), format!("{name} Sol"));
            for environment in ["work", "dot"] {
                let model = report(id, UNKNOWN, environment);
                assert_eq!(model.variant, UNKNOWN);
                assert_eq!(model.model_name(), name);
            }
        }
        for (id, name) in [("gpt-6.1", "GPT-6.1"), ("gpt-5.6", "GPT-5.6")] {
            for environment in Environment::ALL.map(Environment::id) {
                let model = report(id, UNKNOWN, environment);
                assert_eq!(model.variant, UNKNOWN);
                assert_eq!(model.model_name(), name);
            }
        }
    }

    #[test]
    fn invalid_or_implicit_model_choices_are_rejected() {
        assert!(parse(None).is_err());
        for arguments in [
            json!({}),
            json!({"model_id": "gpt-6", "environment": "chat"}),
            json!({"variant": "sol", "environment": "chat"}),
            json!({"model_id": 62, "variant": UNKNOWN, "environment": "chat"}),
            json!({"model_id": "gpt-6", "variant": 42, "environment": "chat"}),
            json!({"model_id": "gpt-6", "variant": "gpt-6-sol", "environment": "chat"}),
            json!({"model_id": "gpt-6", "variant": "sol", "environment": "chat", "extra": true}),
            json!({"model_id": "gpt-6.2", "variant": "terra", "environment": "chat"}),
            json!({"model_id": "gpt-6-sol", "variant": UNKNOWN, "environment": "chat"}),
            json!({"model_id": "vendor/model", "variant": "astra", "environment": "chat"}),
            json!({"model_id": "", "variant": UNKNOWN, "environment": "chat"}),
            json!({"model_id": "-model", "variant": UNKNOWN, "environment": "chat"}),
            json!({"model_id": "model\n", "variant": UNKNOWN, "environment": "chat"}),
            json!({
                "model_id": "a".repeat(MODEL_ID_MAX_LENGTH + 1),
                "variant": UNKNOWN,
                "environment": "chat"
            }),
        ] {
            assert!(parse(Some(&arguments)).is_err(), "{arguments}");
        }
    }

    #[test]
    fn only_resolved_models_receive_a_rate() {
        for family in &FAMILIES {
            for &variant in family.variants {
                let report = report(family.id, variant, "work");
                assert_eq!(
                    report.model_rate().map(|rate| rate.model_id),
                    Some(format!("{}-{variant}", family.id).as_str())
                );
            }
        }
        assert_eq!(
            report("gpt-6.2", UNKNOWN, "chat")
                .model_rate()
                .map(|rate| rate.model_id),
            Some("gpt-6.2-sol")
        );
        assert!(report("gpt-6.2", UNKNOWN, "work").model_rate().is_none());
        assert!(report("gpt-6", UNKNOWN, "dot").model_rate().is_none());
        assert!(
            report("vendor/model", UNKNOWN, "dot")
                .model_rate()
                .is_none()
        );
    }

    #[test]
    fn environment_is_required_and_accepts_only_listed_values() {
        let mut arguments = json!({"model_id": "gpt-6", "variant": UNKNOWN});
        assert_eq!(
            parse(Some(&arguments)),
            Err("catdesk_instruction requires environment.")
        );
        for wrong_type in [Value::Null, json!(42)] {
            arguments["environment"] = wrong_type;
            assert_eq!(
                parse(Some(&arguments)),
                Err("catdesk_instruction requires environment.")
            );
        }
        for unsupported in ["", "api", "CHAT"] {
            arguments["environment"] = json!(unsupported);
            assert_eq!(
                parse(Some(&arguments)),
                Err("environment must be chat, work, or dot.")
            );
        }
    }
}
