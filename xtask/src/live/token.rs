//! The exe.dev VM token (exe.dev doc `https-api-local-key`): one script
//! signs it, for `vm-live` (`dashboard.rs`, `forged-user`) and for
//! `dash-audit --url` (`audit/mod.rs`).

use super::remote::quote;

/// What the script prints once the proxy takes a token.
#[derive(Clone, Copy)]
pub enum Print {
    /// The token, one line: the caller sends it itself.
    Token,
    /// The answer: the body, then `\n<status>`.
    Answer,
}

/// A `sh` script that signs a VM token for `host` that expires in 5
/// minutes with each key `ssh -G <host>` names, and asks `url` with it
/// and `headers` (curl arguments, already quoted). The first token the
/// proxy does not refuse (no answer, a redirect to the login, 401) wins:
/// the script prints what `print` says and exits 0. When none wins it
/// prints `\n0` and exits 1.
pub fn vm_token(host: &str, headers: &str, url: &str, print: Print) -> String {
    let emit = match print {
        Print::Token => r#"printf '%s\n' "$t""#,
        Print::Answer => r#"printf '%s\n' "$out""#,
    };
    format!(
        r#"h={host}; p="{{\"exp\":$(( $(date +%s) + 300 ))}}"
b64url() {{ tr -d '\n=' | tr '+/' '-_'; }}
for k in $(ssh -G "$h" 2>/dev/null | awk '$1 == "identityfile" {{ print $2 }}'); do
  k=$(printf '%s' "$k" | sed "s|^~|$HOME|"); [ -f "$k" ] || continue
  sig=$(printf '%s' "$p" | ssh-keygen -Y sign -f "$k" -n "v0@$h" 2>/dev/null) || continue
  t="exe0.$(printf '%s' "$p" | base64 | b64url).$(printf '%s\n' "$sig" | sed '1d;$d' | b64url)"
  out=$(curl -sS --max-time 40 -w '\n%{{http_code}}' -H "X-Exedev-Authorization: Bearer $t" {headers} {url})
  case "$out" in *000|*30[0-9]|*401) continue ;; esac
  {emit}; exit 0
done
printf '\n0\n'; exit 1"#,
        host = quote(host),
        url = quote(url),
    )
}
