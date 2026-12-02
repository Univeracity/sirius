#[derive(Debug, Clone)]
pub struct ParsedCommand {
    pub verb: String,
    pub target: String,
}

/// Intentional repair fixture: borrow-after-move and mismatched String/&str return.
pub fn parse_command(input: &str) -> Result<ParsedCommand, String> {
    let owned = input.trim().to_string();
    let parts: Vec<&str> = owned.split_whitespace().collect();
    if parts.len() < 2 {
        return Err(owned);
    }
    let verb = owned;
    let target = parts[1].to_string();
    Ok(ParsedCommand { verb, target })
}
