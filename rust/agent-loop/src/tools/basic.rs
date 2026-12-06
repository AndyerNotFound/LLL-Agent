use crate::model::ToolCall;
use crate::tool::{Tool, ToolContext, ToolResult, ToolSchema};
use serde_json::{json, Value};
use std::thread;
use std::time::Duration;

pub struct EchoTool;
impl Tool for EchoTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "echo".into(),
            description: "Return the provided text".into(),
            parameters: json!({"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}),
        }
    }
    fn execute(&self, _: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        let args = call.parsed_arguments()?;
        Ok(ToolResult::ok(
            call,
            args.get("text").and_then(Value::as_str).unwrap_or_default(),
        ))
    }
}

pub struct CalculatorTool;
impl Tool for CalculatorTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "calc".into(),
            description: "Evaluate basic arithmetic with parentheses".into(),
            parameters: json!({"type":"object","properties":{"expression":{"type":"string"}},"required":["expression"]}),
        }
    }
    fn execute(&self, _: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        let args = call.parsed_arguments()?;
        let expression = args
            .get("expression")
            .and_then(Value::as_str)
            .ok_or("expression is required")?;
        let value = Parser::new(expression).parse()?;
        let rendered = if value.fract() == 0.0 && value.abs() < 1e15 {
            format!("{value:.0}")
        } else {
            value.to_string()
        };
        Ok(ToolResult::ok(call, format!("{expression} = {rendered}")))
    }
}
struct Parser<'a> {
    input: &'a [u8],
    at: usize,
}
impl<'a> Parser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            input: input.as_bytes(),
            at: 0,
        }
    }
    fn parse(mut self) -> Result<f64, String> {
        let value = self.expr()?;
        self.skip();
        if self.at != self.input.len() {
            return Err(format!(
                "unexpected character '{}'",
                self.input[self.at] as char
            ));
        }
        if value.is_finite() {
            Ok(value)
        } else {
            Err("result is not finite".into())
        }
    }
    fn expr(&mut self) -> Result<f64, String> {
        let mut value = self.term()?;
        loop {
            self.skip();
            if self.eat(b'+') {
                value += self.term()?;
            } else if self.eat(b'-') {
                value -= self.term()?;
            } else {
                return Ok(value);
            }
        }
    }
    fn term(&mut self) -> Result<f64, String> {
        let mut value = self.factor()?;
        loop {
            self.skip();
            if self.eat(b'*') {
                value *= self.factor()?;
            } else if self.eat(b'/') {
                let divisor = self.factor()?;
                if divisor == 0.0 {
                    return Err("division by zero".into());
                }
                value /= divisor;
            } else {
                return Ok(value);
            }
        }
    }
    fn factor(&mut self) -> Result<f64, String> {
        self.skip();
        if self.eat(b'-') {
            return Ok(-self.factor()?);
        }
        if self.eat(b'+') {
            return self.factor();
        }
        if self.eat(b'(') {
            let value = self.expr()?;
            self.skip();
            if !self.eat(b')') {
                return Err("missing closing parenthesis".into());
            }
            return Ok(value);
        }
        let start = self.at;
        while self.at < self.input.len()
            && (self.input[self.at].is_ascii_digit() || self.input[self.at] == b'.')
        {
            self.at += 1;
        }
        if start == self.at {
            return Err("expected number".into());
        }
        std::str::from_utf8(&self.input[start..self.at])
            .map_err(|e| e.to_string())?
            .parse::<f64>()
            .map_err(|e| e.to_string())
    }
    fn skip(&mut self) {
        while self.at < self.input.len() && self.input[self.at].is_ascii_whitespace() {
            self.at += 1;
        }
    }
    fn eat(&mut self, byte: u8) -> bool {
        self.skip();
        if self.input.get(self.at) == Some(&byte) {
            self.at += 1;
            true
        } else {
            false
        }
    }
}

pub struct SleepTool {
    max_millis: u64,
}
impl SleepTool {
    pub fn new(max_millis: u64) -> Self {
        Self { max_millis }
    }
}
impl Default for SleepTool {
    fn default() -> Self {
        Self::new(5000)
    }
}
impl Tool for SleepTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "sleep".into(),
            description: "Sleep for a bounded number of milliseconds".into(),
            parameters: json!({"type":"object","properties":{"millis":{"type":"integer"}},"required":["millis"]}),
        }
    }
    fn execute(&self, _: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        let args = call.parsed_arguments()?;
        let millis = args
            .get("millis")
            .and_then(Value::as_u64)
            .ok_or("millis must be a non-negative integer")?
            .min(self.max_millis);
        thread::sleep(Duration::from_millis(millis));
        Ok(ToolResult::ok(call, format!("slept {millis}ms")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn calculator_obeys_precedence_and_parentheses() {
        let value = Parser::new("(1 + 2) * 7 - 1").parse().unwrap();
        assert_eq!(value, 20.0);
    }
    #[test]
    fn calculator_rejects_division_by_zero() {
        assert!(Parser::new("1 / 0").parse().is_err());
    }
}
