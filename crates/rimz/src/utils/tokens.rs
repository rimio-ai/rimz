pub fn estimate(text: &str) -> u64 {
    tiktoken_rs::o200k_base_singleton()
        .encode_ordinary(text)
        .len() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimate_counts_o200k_tokens() {
        assert_eq!(estimate(""), 0);
        assert_eq!(estimate("hello world"), 2);
        let code = "fn main() {\n    println!(\"{}\", 40 + 2);\n}\n";
        assert_eq!(estimate(code), estimate(code));
        assert!(estimate(code) > 5);
    }

    #[test]
    fn special_token_markers_read_as_plain_text() {
        assert!(estimate("<|endoftext|>") > 1);
    }
}
