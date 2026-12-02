use crate::parser::ParsedCommand;

/// Intentional repair fixture: takes `&ParsedCommand` while `lib.rs` passes owned `ParsedCommand`,
/// and returns integer instead of `Result<String, String>`.
pub fn dispatch(cmd: &ParsedCommand) -> Result<String, String> {
    match cmd.verb.as_str() {
        "PING" => Ok(format!("PONG {}", cmd.target)),
        _ => 404,
    }
}
