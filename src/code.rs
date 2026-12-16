use std::fmt;
use std::str::FromStr;

use data_encoding::BASE32_NOPAD;
use iroh::{EndpointAddr, EndpointId};

const PREFIX: &str = "varco";

/// Where the shared PC is. Being let in also takes an allowed key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Code(EndpointAddr);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("malformed code")]
pub struct CodeError;

impl Code {
    pub fn new(addr: EndpointAddr) -> Self {
        Self(addr)
    }

    /// The code goes through chats: it must not tell anyone the address of the shared PC.
    pub fn without_ips(self) -> Self {
        let relays = self.0.addrs.into_iter().filter(|addr| addr.is_relay());
        Self(EndpointAddr::from_parts(self.0.id, relays))
    }

    pub fn id(&self) -> EndpointId {
        self.0.id
    }

    pub fn addr(&self) -> &EndpointAddr {
        &self.0
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let bytes = postcard::to_stdvec(&self.0).map_err(|_| fmt::Error)?;
        write!(f, "{PREFIX}{}", BASE32_NOPAD.encode(&bytes).to_lowercase())
    }
}

impl FromStr for Code {
    type Err = CodeError;

    fn from_str(pasted: &str) -> Result<Self, CodeError> {
        let code: String = pasted
            .chars()
            .filter(|c| !c.is_whitespace() && !"\"'`".contains(*c))
            .collect::<String>()
            .to_lowercase();
        let encoded = code.strip_prefix(PREFIX).ok_or(CodeError)?.to_uppercase();
        let bytes = BASE32_NOPAD
            .decode(encoded.as_bytes())
            .map_err(|_| CodeError)?;
        let (addr, rest) =
            postcard::take_from_bytes::<EndpointAddr>(&bytes).map_err(|_| CodeError)?;
        (rest.is_empty() && !addr.is_empty())
            .then_some(Self(addr))
            .ok_or(CodeError)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;

    fn code() -> Code {
        let addr = EndpointAddr::new(SecretKey::generate().public())
            .with_relay_url("https://relay.example.org".parse().unwrap())
            .with_ip_addr("192.0.2.7:4433".parse().unwrap());
        Code::new(addr)
    }

    #[test]
    fn a_code_survives_what_chats_do_to_it() {
        let code = code();
        let text = code.to_string();
        assert!(text.starts_with("varco"));
        let wrapped: String = text
            .chars()
            .enumerate()
            .flat_map(|(i, c)| (i % 40 == 39).then_some('\n').into_iter().chain([c]))
            .collect();
        for pasted in [
            text.clone(),
            format!(" {text}\r\n"),
            format!("`{text}`"),
            text.to_uppercase(),
            wrapped,
        ] {
            assert_eq!(pasted.parse(), Ok(code.clone()), "{pasted}");
        }
    }

    #[test]
    fn the_shared_code_holds_no_ip_address() {
        let shared = code().without_ips();
        assert_eq!(shared.addr().ip_addrs().count(), 0);
        assert_eq!(shared.addr().relay_urls().count(), 1);
        assert_eq!(shared.to_string().parse(), Ok(shared));
    }

    #[test]
    fn incomplete_or_foreign_text_is_refused() {
        let text = code().to_string();
        for bad in ["", "varco", "hello", &text[..text.len() - 8], &text[5..]] {
            assert_eq!(bad.parse::<Code>(), Err(CodeError), "{bad}");
        }
    }
}
