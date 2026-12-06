use std::collections::HashMap;

use adlamrub_contracts::Problem;
use jsonschema::Validator;
use serde_json::Value;

use crate::agent::{Invocation, ToolCall, ToolRequest, ToolSet, ToolSpec, problem};

pub(crate) const MAX_REGISTERED_TOOLS: usize = 64;
const MAX_TOOL_ARGUMENT_BYTES: usize = 16 * 1024;

pub(crate) struct ToolRegistry<'a> {
    tools: &'a dyn ToolSet,
    specs: Vec<ToolSpec>,
    validators: HashMap<String, Validator>,
}

impl<'a> ToolRegistry<'a> {
    pub(crate) fn new(
        tools: &'a dyn ToolSet,
        client_file: bool,
        client_device: Option<&adlamrub_contracts::LocalBleDevice>,
    ) -> Result<Self, Problem> {
        let mut specs = tools.specs().to_vec();
        if client_file {
            specs.push(crate::client_file::spec());
        }
        if let Some(device) = client_device {
            specs.push(crate::client_press::spec(device));
        }
        if specs.len() > MAX_REGISTERED_TOOLS {
            return Err(problem(
                "invalid_tool_catalog",
                "The tool catalog exceeds 64 entries.",
            ));
        }
        let mut validators = HashMap::with_capacity(specs.len());
        for spec in &specs {
            let name = spec.name.as_str();
            if !(1..=64).contains(&name.len())
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            {
                return Err(problem(
                    "invalid_tool_catalog",
                    "A registered tool has an invalid name.",
                ));
            }
            if validators.contains_key(name) {
                return Err(problem(
                    "invalid_tool_catalog",
                    "A tool name is registered more than once.",
                ));
            }
            if !spec.parameters.is_object() {
                return Err(problem(
                    "invalid_tool_catalog",
                    "A tool's input schema must be a JSON object.",
                ));
            }
            let validator = jsonschema::validator_for(&spec.parameters).map_err(|_| {
                problem(
                    "invalid_tool_catalog",
                    "A tool's input schema could not be compiled.",
                )
            })?;
            validators.insert(spec.name.clone(), validator);
        }
        Ok(Self {
            tools,
            specs,
            validators,
        })
    }

    pub(crate) fn specs(&self) -> &[ToolSpec] {
        &self.specs
    }

    pub(crate) fn tools(&self) -> &dyn ToolSet {
        self.tools
    }

    pub(crate) fn prepare<'b>(
        &self,
        invocation: Invocation,
        call: &'b ToolCall,
    ) -> Result<ToolRequest<'b>, Problem> {
        let name = call.function.name.as_str();
        let validator = self
            .validators
            .get(name)
            .ok_or_else(|| problem("unknown_tool", "The requested tool is unavailable."))?;
        if call.function.arguments.len() > MAX_TOOL_ARGUMENT_BYTES {
            return Err(problem(
                "invalid_tool_arguments",
                "Tool arguments exceed 16 KiB.",
            ));
        }
        let value: Value =
            serde_json::from_str(&call.function.arguments).map_err(|_| invalid_arguments())?;
        if !value.is_object() || !validator.is_valid(&value) {
            return Err(invalid_arguments());
        }
        let Value::Object(arguments) = value else {
            unreachable!("validated argument object")
        };
        Ok(ToolRequest {
            invocation,
            call_id: &call.id,
            name,
            arguments,
        })
    }
}

fn invalid_arguments() -> Problem {
    problem(
        "invalid_tool_arguments",
        "Tool arguments must be a JSON object matching the registered input schema.",
    )
}
