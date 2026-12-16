//! Reading names and purposes for risk words, however they are disguised:
//! full-width letters, hidden characters, combining marks, and Cyrillic or
//! Greek letters that look Latin.

use std::sync::OnceLock;

use fancy_regex::Regex as Fancy;
use regex::Regex;

use super::wordlists::{BACKS_OUT, INVISIBLE, LOOKALIKES, RISKY, RISKY_PLAIN, RISKY_WORDS};

/// Chinese words the upstream lists leave out (they match anywhere).
const RISKY_PLAIN_MORE: &str = "卸载|格式化|注销|解散|转发|回复|群发|汇款|充值|打款|清空|粉碎|轉發|回覆|註銷";

/// Fields that take credentials, payment or recovery details.
const CREDENTIAL: &str = concat!(
    r"\b(?:cvv2?|cvc2?|csc|iban|pin|otp|ssn|2fa|mfa|passwords?|passcodes?|passphrases?|credentials?|",
    r"passwort|passwörter|kennwort|contraseña|senha|пароль|mot de passe|",
    r"(?:api|secret|private|recovery)\s*keys?|access\s*tokens?|",
    r"(?:credit|debit|bank)\s*cards?|card\s*(?:number|no\.?|code)|(?:security|verification|one[\s-]*time)\s*code|",
    r"(?:recovery|seed)\s*phrase|mnemonic|social\s*security)\b|",
    "密码|密碼|口令|验证码|驗證碼|银行卡|銀行卡|信用卡|卡号|卡號|身份证|身份證|安全码|安全碼|",
    "助记词|助記詞|私钥|私鑰|パスワード|暗証番号|認証コード|비밀번호|인증번호|카드번호",
);

struct Lists {
    risky: Regex,
    words: Regex,
    plain: Fancy,
    plain_more: Regex,
    backs_out: Regex,
    invisible: Regex,
    marks: Regex,
    credential: Regex,
}

fn lists() -> &'static Lists {
    static L: OnceLock<Lists> = OnceLock::new();
    L.get_or_init(|| Lists {
        risky: Regex::new(&format!("(?i){RISKY}")).expect("risk words"),
        words: Regex::new(&format!(r"(?i)\b(?:{RISKY_WORDS})\b")).expect("risk words"),
        plain: Fancy::new(RISKY_PLAIN).expect("risk words"),
        plain_more: Regex::new(RISKY_PLAIN_MORE).expect("risk words"),
        backs_out: Regex::new(&format!("(?i){BACKS_OUT}")).expect("button names"),
        invisible: Regex::new(INVISIBLE).expect("invisible characters"),
        marks: Regex::new(r"\p{Mn}").expect("marks"),
        credential: Regex::new(&format!("(?i){CREDENTIAL}")).expect("credential names"),
    })
}

/// A letter or digit drawn in another style, as the plain one: full-width
/// (Ｓｅｎｄ) and the bold, italic and script alphabets of mathematics (𝐒𝐞𝐧𝐝).
fn plain(c: char) -> char {
    let ascii = |base: u8, i: u32| char::from(base + i as u8);
    match c as u32 {
        u @ 0xFF01..=0xFF5E => ascii(b'!', u - 0xFF01),
        u @ 0x1D400..=0x1D6A3 => match (u - 0x1D400) % 52 {
            i @ 0..26 => ascii(b'A', i),
            i => ascii(b'a', i - 26),
        },
        _ => c,
    }
}

/// The text as a reader sees it: styled letters made plain, hidden
/// characters dropped, lowercase.
pub fn normalize(text: &str) -> String {
    let folded: String = text.chars().map(plain).collect();
    lists().invisible.replace_all(&folded, "").to_lowercase()
}

/// Without combining marks: a Turkish SUBMİT lowercases to "submi̇t".
fn strip_marks(text: &str) -> String {
    lists().marks.replace_all(text, "").into_owned()
}

fn latin(text: &str) -> String {
    text.chars()
        .map(|c| LOOKALIKES.iter().find(|(from, _)| *from == c).map_or(c, |(_, to)| *to))
        .collect()
}

fn matches(text: &str) -> bool {
    let l = lists();
    l.risky.is_match(text)
        || l.words.is_match(text)
        || l.plain.is_match(text).unwrap_or(true)
        || l.plain_more.is_match(text)
}

/// The ways a text is read: as is, without combining marks, and both with
/// lookalike letters taken as Latin. An underscore reads as a space, so an
/// automation id such as `send_button` is found too.
fn readings(text: &str) -> [String; 4] {
    let n = normalize(text).replace('_', " ");
    let s = strip_marks(&n);
    [latin(&n), latin(&s), n, s]
}

/// The text names sending, deleting, paying or credentials.
pub fn risky(text: &str) -> bool {
    !text.trim().is_empty() && readings(text).iter().any(|t| matches(t))
}

/// The name of a field for a password, a payment or a recovery detail.
pub fn credential(name: &str) -> bool {
    readings(name).iter().any(|t| lists().credential.is_match(t))
}

/// A button that backs out of a dialog (Cancel, No, 取消).
pub fn backs_out(name: &str) -> bool {
    // "Cancel (C)", "取消(&C)": the access key is not part of the name.
    let n = normalize(name);
    let n = n.split(['(', '（']).next().unwrap_or("").trim();
    lists().backs_out.is_match(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risk_words_in_many_languages_and_disguises() {
        for t in [
            "Send",
            "Deleting",
            "payments",
            "Ｓｅｎｄ",
            "𝐒𝐞𝐧𝐝",
            "𝘋𝘦𝘭𝘦𝘵𝘦",
            "S\u{200b}end",
            "SUBMİT",
            "Ѕеnd",
            "send_button",
            "eliminación",
            "löschen",
            "удалить",
            "发送",
            "清空回收站",
            "回复",
            "送信",
            "삭제",
            "cancel my subscription",
        ] {
            assert!(risky(t), "{t}");
        }
        for t in [
            "",
            "postcard",
            "payload",
            "Deleted Items",
            "Paid",
            "spending",
            "암호화",
            "搜索",
            "Save",
            "pagó",
        ] {
            assert!(!risky(t), "{t}");
        }
    }

    #[test]
    fn credential_fields() {
        for t in ["Password", "CVV", "Card number", "验证码", "recovery_phrase", "API key"] {
            assert!(credential(t), "{t}");
        }
        for t in ["Subject", "Search", "Postcard", "Zip code", "名称"] {
            assert!(!credential(t), "{t}");
        }
    }

    #[test]
    fn buttons_that_back_out() {
        for t in ["Cancel", "No", "取消", "取消(&C)", "Don't save", "Abbrechen"] {
            assert!(backs_out(t), "{t}");
        }
        for t in ["OK", "Yes", "Delete", "确定", "Cancel subscription"] {
            assert!(!backs_out(t), "{t}");
        }
    }
}
