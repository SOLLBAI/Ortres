//! `browserHelperSource` of `apps/server/src/provider/antigravityAuthSupport.ts` as a helper of
//! this executable: what the Antigravity runtime runs in place of a browser.

use std::io::Write;

use crate::antigravity_auth_support::ANTIGRAVITY_AUTH_BROWSER_MARKER;

/// The first argument that selects this helper; the link follows it.
pub const ARGUMENT: &str = "__antigravity-browser";

fn report(args: &[String], output: &mut impl Write) -> std::io::Result<()> {
    let Some(link) = args.first() else {
        return Ok(());
    };
    let link = serde_json::to_string(link)?;
    output.write_all(format!("{ANTIGRAVITY_AUTH_BROWSER_MARKER}{link}\n").as_bytes())?;
    output.flush()
}

/// Returns the exit code. It is 0 also when nobody reads the link any more: Python would open a
/// real browser after a failure.
pub fn run(args: &[String]) -> i32 {
    let _ = report(args, &mut std::io::stderr());
    0
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::antigravity_auth_support::decode_browser_helper_url;

    #[test]
    fn writes_the_link_as_the_node_helper_does() {
        let link = "https://example.test/auth?state=a\"b\\c&scope=é";
        let mut output = Vec::new();
        report(&[link.to_owned()], &mut output).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert_eq!(
            output,
            "__T3_ANTIGRAVITY_AUTH_URL__\"https://example.test/auth?state=a\\\"b\\\\c&scope=é\"\n"
        );
        let json = output
            .trim_end()
            .strip_prefix(ANTIGRAVITY_AUTH_BROWSER_MARKER);
        assert_eq!(decode_browser_helper_url(json.unwrap()).unwrap(), link);
    }

    #[test]
    fn succeeds_when_nobody_reads_the_link() {
        struct Gone;
        impl Write for Gone {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        assert!(report(&["https://example.test".to_owned()], &mut Gone).is_err());
        assert_eq!(run(&[]), 0);
    }
}
