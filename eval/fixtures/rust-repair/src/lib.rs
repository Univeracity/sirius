pub mod cache;
pub mod parser;
pub mod router;

pub fn handle_request(raw: &str) -> Result<String, String> {
    let req = parser::parse_command(raw)?;
    router::dispatch(req)
}
