use std::str::FromStr;

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
pub(crate) struct Argon2idParams {
    pub(crate) time: Option<u32>,
    pub(crate) memory: Option<u32>,
    pub(crate) parallelism: Option<u32>,
}

impl FromStr for Argon2idParams {
    type Err = String;

    #[inline]
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut result = Self {
            time: None,
            memory: None,
            parallelism: None,
        };
        for param in s.split(',') {
            let (slot, n) = match param.split_once('=') {
                Some(("t", n)) => (&mut result.time, n),
                Some(("m", n)) => (&mut result.memory, n),
                Some(("p", n)) => (&mut result.parallelism, n),
                _ => return Err(format!("Unknown parameter `{param}`")),
            };
            *slot = Some(
                n.parse()
                    .map_err(|it: std::num::ParseIntError| it.to_string())?,
            );
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_argon2id_params() {
        assert_eq!(
            Argon2idParams::from_str("t=1,m=2,p=3"),
            Ok(Argon2idParams {
                time: Some(1),
                memory: Some(2),
                parallelism: Some(3),
            })
        );
        assert_eq!(
            Argon2idParams::from_str("t=1,p=3"),
            Ok(Argon2idParams {
                time: Some(1),
                memory: None,
                parallelism: Some(3),
            })
        );
    }

    #[test]
    fn parse_argon2id_empty_params() {
        assert!(Argon2idParams::from_str("").is_err());
    }

    #[test]
    fn parse_argon2id_unknown_parms() {
        assert!(Argon2idParams::from_str("a=1").is_err());
        assert!(Argon2idParams::from_str("t=1,a=1").is_err());
    }

    #[test]
    fn parse_argon2id_invalid_parms() {
        assert!(Argon2idParams::from_str("t").is_err());
        assert!(Argon2idParams::from_str("t=").is_err());
        assert!(Argon2idParams::from_str(",").is_err());
        assert!(Argon2idParams::from_str("t=1,").is_err());
        assert!(Argon2idParams::from_str("t=x").is_err());
        assert!(Argon2idParams::from_str("m=x").is_err());
        assert!(Argon2idParams::from_str("p=x").is_err());
    }
}
