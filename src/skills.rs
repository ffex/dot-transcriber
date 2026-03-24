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

/// Detect all intended skills from a transcript.
///
/// Scans for all known trigger phrases (most-specific first) and returns one
/// `SkillMatch` per trigger found, with content segmented between triggers.
/// Falls back to a single `Skill::Notes` match with the full transcript when
/// no explicit trigger is found.
pub fn detect_skills(transcript: &str) -> Vec<SkillMatch> {
    let lower = transcript.to_lowercase();

    // Patterns ordered most-specific first within each group so that when two
    // patterns share the same start position the longer one wins.
    let patterns: &[(&str, Skill)] = &[
        // --- Article ---
        ("scrivi un articolo su ", Skill::Article),
        ("scrivi un articolo riguardo ", Skill::Article),
        ("scrivi un articolo circa ", Skill::Article),
        ("scrivi un articolo ", Skill::Article),
        ("voglio scrivere un articolo su ", Skill::Article),
        ("voglio scrivere un articolo ", Skill::Article),
        ("write an article about ", Skill::Article),
        ("write an article on ", Skill::Article),
        ("write an article ", Skill::Article),
        // --- Notes (explicit) ---
        ("fai una nota di brainstorming su ", Skill::Notes),
        ("fai una nota di brainstorming ", Skill::Notes),
        ("fai un brainstorming su ", Skill::Notes),
        ("fai un brainstorming ", Skill::Notes),
        ("una nota di brainstorming su ", Skill::Notes),
        ("una nota di brainstorming ", Skill::Notes),
        ("brainstorming su ", Skill::Notes),
        ("fai una bozza su ", Skill::Notes),
        ("fai una bozza di ", Skill::Notes),
        ("una bozza su ", Skill::Notes),
        ("fai una nota su ", Skill::Notes),
        ("crea una nota su ", Skill::Notes),
        ("scrivi una nota su ", Skill::Notes),
        ("make a note about ", Skill::Notes),
        ("make a note on ", Skill::Notes),
        ("brainstorm about ", Skill::Notes),
        ("brainstorm on ", Skill::Notes),
    ];

    // Collect all matches; skip any pattern whose start position falls within the
    // trigger span [existing_start..existing_content_start) of an already-added match
    // (handles sub-patterns like "brainstorming su " appearing inside the trigger text
    // of "fai un brainstorming su ").
    let mut matches: Vec<(usize, usize, Skill)> = Vec::new(); // (start, content_start, skill)
    'outer: for (pattern, skill) in patterns {
        if let Some(pos) = lower.find(pattern) {
            let content_start = pos + pattern.len();
            for &(existing_start, existing_content_start, _) in &matches {
                if pos >= existing_start && pos < existing_content_start {
                    continue 'outer;
                }
            }
            matches.push((pos, content_start, skill.clone()));
        }
    }

    if matches.is_empty() {
        return vec![SkillMatch {
            skill: Skill::Notes,
            content: transcript.to_string(),
        }];
    }

    matches.sort_by_key(|(pos, _, _)| *pos);

    let mut result = Vec::new();
    for i in 0..matches.len() {
        let (_, content_start, ref skill) = matches[i];
        let content_end = if i + 1 < matches.len() {
            matches[i + 1].0
        } else {
            transcript.len()
        };
        let content = transcript[content_start..content_end]
            .trim()
            .trim_end_matches(|c: char| c == '.' || c == ',')
            .trim()
            .to_string();

        if !content.is_empty() {
            result.push(SkillMatch {
                skill: skill.clone(),
                content,
            });
        }
    }

    if result.is_empty() {
        vec![SkillMatch {
            skill: Skill::Notes,
            content: transcript.to_string(),
        }]
    } else {
        result
    }
}

/// Detect the primary (first) skill — kept for backwards compatibility.
#[allow(dead_code)]
pub fn detect_skill(transcript: &str) -> SkillMatch {
    detect_skills(transcript).into_iter().next().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_article_italian() {
        let matches = detect_skills("Scrivi un articolo su Rust e WebAssembly");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].skill, Skill::Article);
        assert_eq!(matches[0].content, "Rust e WebAssembly");
    }

    #[test]
    fn test_detect_article_italian_voglio() {
        let matches = detect_skills("voglio scrivere un articolo su machine learning");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].skill, Skill::Article);
        assert_eq!(matches[0].content, "machine learning");
    }

    #[test]
    fn test_detect_article_english() {
        let matches = detect_skills("Write an article about microservices");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].skill, Skill::Article);
        assert_eq!(matches[0].content, "microservices");
    }

    #[test]
    fn test_detect_article_case_insensitive() {
        let matches = detect_skills("SCRIVI UN ARTICOLO SU intelligenza artificiale");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].skill, Skill::Article);
        assert_eq!(matches[0].content, "intelligenza artificiale");
    }

    #[test]
    fn test_detect_notes_fallback() {
        let matches = detect_skills("Oggi ho avuto una riunione interessante");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].skill, Skill::Notes);
        assert_eq!(matches[0].content, "Oggi ho avuto una riunione interessante");
    }

    #[test]
    fn test_detect_article_no_topic_falls_back_to_notes() {
        let matches = detect_skills("scrivi un articolo su ");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].skill, Skill::Notes);
    }

    #[test]
    fn test_detect_preserves_original_case_in_topic() {
        let matches = detect_skills("scrivi un articolo su Il Futuro di Rust");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].skill, Skill::Article);
        assert_eq!(matches[0].content, "Il Futuro di Rust");
    }

    #[test]
    fn test_detect_article_english_on() {
        let matches = detect_skills("write an article on distributed systems");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].skill, Skill::Article);
        assert_eq!(matches[0].content, "distributed systems");
    }

    #[test]
    fn test_detect_multiple_actions() {
        let matches = detect_skills(
            "Scrivi un articolo su Rust. Fai un brainstorming su Rust nei sistemi embedded.",
        );
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].skill, Skill::Article);
        assert_eq!(matches[0].content, "Rust");
        assert_eq!(matches[1].skill, Skill::Notes);
        assert_eq!(matches[1].content, "Rust nei sistemi embedded");
    }

    #[test]
    fn test_detect_brainstorming_and_article() {
        let matches = detect_skills(
            "fai una nota di brainstorming su Kubernetes. scrivi un articolo su Kubernetes in produzione",
        );
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].skill, Skill::Notes);
        assert_eq!(matches[1].skill, Skill::Article);
    }
}
