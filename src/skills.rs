/// Detected skill type based on transcript content.
#[derive(Debug, Clone, PartialEq)]
pub enum Skill {
    Notes,
    Article,
}

/// Result of skill detection: the detected skill and the extracted content/topic.
#[derive(Debug, Clone)]
pub struct SkillMatch {
    pub skill: Skill,
    pub content: String,
}

/// Detect the intended skill from a transcript.
///
/// Matches trigger phrases (case-insensitive) and extracts the remaining text
/// as the topic/content. Falls back to `Skill::Notes` with the full transcript.
pub fn detect_skill(transcript: &str) -> SkillMatch {
    let lower = transcript.to_lowercase();

    let article_patterns = [
        "scrivi un articolo su ",
        "scrivi un articolo riguardo ",
        "scrivi un articolo circa ",
        "scrivi un articolo ",
        "voglio scrivere un articolo su ",
        "voglio scrivere un articolo ",
        "write an article about ",
        "write an article on ",
        "write an article ",
    ];

    for pattern in &article_patterns {
        if let Some(pos) = lower.find(pattern) {
            let topic_start = pos + pattern.len();
            let topic = transcript[topic_start..].trim().to_string();
            return if !topic.is_empty() {
                SkillMatch {
                    skill: Skill::Article,
                    content: topic,
                }
            } else {
                // Trigger phrase matched but no topic provided — fall back to Notes
                SkillMatch {
                    skill: Skill::Notes,
                    content: transcript.to_string(),
                }
            };
        }
    }

    SkillMatch {
        skill: Skill::Notes,
        content: transcript.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_article_italian() {
        let m = detect_skill("Scrivi un articolo su Rust e WebAssembly");
        assert_eq!(m.skill, Skill::Article);
        assert_eq!(m.content, "Rust e WebAssembly");
    }

    #[test]
    fn test_detect_article_italian_voglio() {
        let m = detect_skill("voglio scrivere un articolo su machine learning");
        assert_eq!(m.skill, Skill::Article);
        assert_eq!(m.content, "machine learning");
    }

    #[test]
    fn test_detect_article_english() {
        let m = detect_skill("Write an article about microservices");
        assert_eq!(m.skill, Skill::Article);
        assert_eq!(m.content, "microservices");
    }

    #[test]
    fn test_detect_article_case_insensitive() {
        let m = detect_skill("SCRIVI UN ARTICOLO SU intelligenza artificiale");
        assert_eq!(m.skill, Skill::Article);
        assert_eq!(m.content, "intelligenza artificiale");
    }

    #[test]
    fn test_detect_notes_fallback() {
        let m = detect_skill("Oggi ho avuto una riunione interessante");
        assert_eq!(m.skill, Skill::Notes);
        assert_eq!(m.content, "Oggi ho avuto una riunione interessante");
    }

    #[test]
    fn test_detect_article_no_topic_falls_back_to_notes() {
        let m = detect_skill("scrivi un articolo su ");
        assert_eq!(m.skill, Skill::Notes);
    }

    #[test]
    fn test_detect_preserves_original_case_in_topic() {
        let m = detect_skill("scrivi un articolo su Il Futuro di Rust");
        assert_eq!(m.skill, Skill::Article);
        assert_eq!(m.content, "Il Futuro di Rust");
    }

    #[test]
    fn test_detect_article_english_on() {
        let m = detect_skill("write an article on distributed systems");
        assert_eq!(m.skill, Skill::Article);
        assert_eq!(m.content, "distributed systems");
    }
}
