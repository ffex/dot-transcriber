use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::config::Config;
use crate::ollama::{ChatRequest, OllamaClient};
use crate::skills::{detect_skills, Skill};
use crate::tools::{Corrector, NoteMeta, NoteWriter, NotesReader, Tool};

/// Represents a generated note.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Note {
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    pub date: DateTime<Utc>,
    pub source: String,
    #[serde(default)]
    pub related_notes: Vec<String>,
}

impl Note {
    /// Convert note to markdown with YAML frontmatter.
    pub fn to_markdown(&self) -> String {
        let mut md = String::new();

        md.push_str("---\n");
        md.push_str(&format!("title: \"{}\"\n", self.title));
        md.push_str(&format!("date: {}\n", self.date.format("%Y-%m-%d")));
        md.push_str(&format!("source: {}\n", self.source));

        if !self.tags.is_empty() {
            md.push_str("tags:\n");
            for tag in &self.tags {
                md.push_str(&format!("  - {}\n", tag));
            }
        }

        if !self.related_notes.is_empty() {
            md.push_str("related:\n");
            for rel in &self.related_notes {
                md.push_str(&format!("  - \"{}\"\n", rel));
            }
        }

        md.push_str("---\n\n");
        md.push_str(&self.content);

        // Render related notes as Obsidian wiki-links (using filenames)
        if !self.related_notes.is_empty() {
            md.push_str("\n\n---\n\n## Note correlate\n\n");
            for rel in &self.related_notes {
                md.push_str(&format!("- [[{}]]\n", rel));
            }
        }

        md
    }

    /// Generate a sanitized filename for this note.
    ///
    /// The filename is the title with whitespaces preserved, only removing
    /// characters that are unsafe for filenames.
    pub fn generate_filename(&self) -> String {
        let safe_title: String = self
            .title
            .chars()
            .filter(|c| !['/', '\\', ':', '*', '?', '"', '<', '>', '|'].contains(c))
            .collect::<String>()
            .replace("  ", " ");
        let safe_title = safe_title.trim();

        format!("{}.md", safe_title)
    }

    /// Return the filename stem (filename without .md extension), used for Obsidian wiki-links.
    pub fn filename_stem(&self) -> String {
        let filename = self.generate_filename();
        filename.strip_suffix(".md").unwrap_or(&filename).to_string()
    }

    /// Sanitize a tag for Obsidian: replace spaces with hyphens, keep only
    /// alphanumeric chars, hyphens, underscores, and forward slashes.
    fn sanitize_tag(tag: &str) -> String {
        tag.replace(' ', "-")
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_' || *c == '/')
            .collect()
    }
}

/// Result returned by the agent after processing a transcript.
pub struct AgentResult {
    pub notes: Vec<Note>,
    pub saved_paths: Vec<PathBuf>,
    pub cleaned_transcript: String,
    pub raw_transcript: String,
    pub skills: Vec<Skill>,
}

/// Agent that orchestrates tools to generate notes from voice transcripts.
pub struct NoteGeneratorAgent {
    corrector: Corrector,
    notes_reader: NotesReader,
    note_writer: NoteWriter,
    ollama: OllamaClient,
    notes_dir: String,
    correction_enabled: bool,
    generation_temperature: f32,
    generation_top_p: f32,
}

impl NoteGeneratorAgent {
    pub fn new(config: &Config) -> Self {
        let corrector_ollama = OllamaClient::new(
            config.ai_model.endpoint.clone(),
            config.ai_model.model.clone(),
        );
        let agent_ollama = OllamaClient::new(
            config.ai_model.endpoint.clone(),
            config.ai_model.model.clone(),
        );

        Self {
            corrector: Corrector::new(
                corrector_ollama,
                config.correction.temperature,
                config.correction.top_p,
            ),
            notes_reader: NotesReader::new(),
            note_writer: NoteWriter::new(),
            ollama: agent_ollama,
            notes_dir: config.output.notes_dir.clone(),
            correction_enabled: config.correction.enabled,
            generation_temperature: config.notes_generation.temperature,
            generation_top_p: config.notes_generation.top_p,
        }
    }

    /// Process a raw transcript through the full agent pipeline.
    pub async fn process_transcript(&self, raw_transcript: String) -> Result<AgentResult> {
        // Step 1: Correct transcription (if enabled)
        log::info!(
            "Agent: Step 1 - Correcting transcription (enabled={})",
            self.correction_enabled
        );
        let cleaned_transcript = if self.correction_enabled {
            match self.corrector.run(raw_transcript.clone()).await {
                Ok(cleaned) => cleaned,
                Err(e) => {
                    log::warn!("Agent: correction failed, using raw transcript: {}", e);
                    raw_transcript.clone()
                }
            }
        } else {
            raw_transcript.clone()
        };

        // Step 2: Detect skills from transcript
        log::info!("Agent: Step 2 - Detecting skills");
        let skill_matches = detect_skills(&cleaned_transcript);
        log::info!(
            "Agent: Step 2 - Detected {} action(s): {:?}",
            skill_matches.len(),
            skill_matches.iter().map(|s| &s.skill).collect::<Vec<_>>()
        );

        // Step 3: Read existing notes index
        log::info!("Agent: Step 3 - Reading existing notes index");
        let existing_notes = match self.notes_reader.run(self.notes_dir.clone()).await {
            Ok(notes) => {
                log::info!(
                    "Agent: Step 3 - Reading existing notes index ({} notes)",
                    notes.len()
                );
                notes
            }
            Err(e) => {
                log::warn!("Agent: failed to read existing notes: {}", e);
                Vec::new()
            }
        };

        // Step 4: Generate notes with LLM — one call per detected action
        let mut all_notes: Vec<Note> = Vec::new();
        let detected_skills: Vec<Skill> = skill_matches.iter().map(|s| s.skill.clone()).collect();

        for (idx, skill_match) in skill_matches.iter().enumerate() {
            log::info!(
                "Agent: Step 4.{} - Generating with LLM (skill: {:?}, content: {} chars)",
                idx + 1,
                skill_match.skill,
                skill_match.content.len()
            );

            let system_prompt = match &skill_match.skill {
                Skill::Article => Self::build_article_system_prompt(&existing_notes),
                Skill::Notes => Self::build_system_prompt(&existing_notes),
            };
            let user_prompt = Self::build_user_prompt(skill_match);

            let temperature = match &skill_match.skill {
                Skill::Article => 0.8,
                Skill::Notes => self.generation_temperature,
            };

            let llm_response = self
                .ollama
                .chat(ChatRequest {
                    system_prompt,
                    user_prompt,
                    temperature,
                    top_p: self.generation_top_p,
                    json_format: true,
                })
                .await
                .with_context(|| format!("Agent: LLM generation failed for action {}", idx + 1))?;

            let json_str = extract_json(&llm_response);
            let notes_response: NotesResponse = parse_notes_response(json_str).map_err(|e| {
                log::error!("Agent: failed to parse notes JSON from LLM (action {}): {}", idx + 1, e);
                log::error!("Agent: raw LLM response ({} chars):\n{}", llm_response.len(), llm_response);
                log::error!("Agent: extracted JSON ({} chars):\n{}", json_str.len(), json_str);
                e
            })?;

            let source = match &skill_match.skill {
                Skill::Article => "voice-article",
                Skill::Notes => "voice-memo",
            };

            let now = Utc::now();
            let batch_notes: Vec<Note> = notes_response
                .notes
                .into_iter()
                .map(|nd| Note {
                    title: nd.title,
                    content: nd.content,
                    tags: nd.tags.iter().map(|t| Note::sanitize_tag(t)).collect(),
                    date: now,
                    source: source.to_string(),
                    related_notes: nd.related_notes.unwrap_or_default(),
                })
                .collect();

            log::info!(
                "Agent: Step 4.{} - Generated {} note(s)",
                idx + 1,
                batch_notes.len()
            );
            all_notes.extend(batch_notes);
        }

        log::info!("Agent: Step 4 - Total notes generated: {}", all_notes.len());

        // Step 4b: Post-process — inject [[links]] for existing note titles and cross-link batch notes
        let notes = Self::post_process_links(all_notes, &existing_notes);

        // Step 5: Save notes
        log::info!("Agent: Step 5 - Saving notes");
        let saved_paths = self
            .note_writer
            .run((notes.clone(), self.notes_dir.clone()))
            .await
            .context("Agent: failed to save notes")?;

        Ok(AgentResult {
            notes,
            saved_paths,
            cleaned_transcript,
            raw_transcript,
            skills: detected_skills,
        })
    }

    /// Build the system prompt, injecting existing notes context.
    fn build_system_prompt(existing_notes: &[NoteMeta]) -> String {
        let mut prompt = String::new();

        // Existing notes context first — so the LLM sees them prominently
        if !existing_notes.is_empty() {
            prompt.push_str("## NOTE ESISTENTI NEL SISTEMA\n\n");
            prompt.push_str("Queste sono le note già presenti nel vault. DEVI consultare questa lista per i link interni e i related_notes.\n\n");

            for note in existing_notes {
                let stem = note
                    .filename
                    .strip_suffix(".md")
                    .unwrap_or(&note.filename);
                prompt.push_str(&format!("- **{}** (file: `{}`)", note.title, stem));
                if !note.date.is_empty() {
                    prompt.push_str(&format!(" ({})", note.date));
                }
                if !note.tags.is_empty() {
                    prompt.push_str(&format!(" [{}]", note.tags.join(", ")));
                }
                prompt.push('\n');
            }

            prompt.push('\n');
        }

        prompt.push_str(r#"Sei un assistente esperto nella creazione di note strutturate per un sistema di gestione della conoscenza personale (second brain) in Obsidian.

Il tuo compito è:
1. Analizzare la trascrizione di un messaggio vocale
2. Identificare i concetti chiave, idee e informazioni importanti
3. Creare una o più note in formato Markdown ben strutturate

Regole per la creazione delle note:
- Se la trascrizione contiene più argomenti distinti, crea note separate per ciascuno
- Ogni nota deve avere un titolo chiaro e descrittivo
- Struttura il contenuto con headers (##), elenchi puntati e formattazione appropriata
- Suggerisci 2-5 tag rilevanti per ogni nota. I tag NON devono contenere spazi (usa il trattino `-` al posto degli spazi, es: "machine-learning" invece di "machine learning")
- Mantieni il tono e l'intento originale del messaggio
- Se ci sono task o azioni da fare, evidenziali chiaramente

## LINK INTERNI (OBBLIGATORIO)

Questa è una funzionalità CRITICA. Devi creare collegamenti tra le note usando la sintassi Obsidian `[[Titolo Nota]]`.

### Regole per i link inline nel contenuto:
- Quando nel contenuto fai riferimento a un concetto o argomento che corrisponde a una nota esistente, DEVI racchiuderlo in `[[nome file]]` usando il NOME FILE (senza .md) dalla lista delle note esistenti, NON il titolo
- Inserisci i link in modo naturale nel testo, non forzarli dove non hanno senso
- Esempio: se esiste una nota con file `Architettura Microservizi`, scrivi "...come descritto in [[Architettura Microservizi]]..."

### Regole per related_notes:
- DEVI popolare il campo "related_notes" con i NOMI FILE (senza .md) delle note esistenti che sono tematicamente correlate
- Controlla i tag in comune e gli argomenti affini per identificare le correlazioni
- Non lasciare "related_notes" vuoto se ci sono note esistenti pertinenti

### Regole per note multiple dalla stessa trascrizione:
- Se crei più note dalla stessa trascrizione, DEVI farle riferimento tra loro con [[link]] nel contenuto
- Ogni nota deve menzionare le altre note generate nello stesso batch dove pertinente"#);

        prompt.push_str(r#"

Formato di output: JSON valido con array "notes" contenente oggetti con campi:
- "title" (stringa)
- "content" (markdown — DEVE contenere [[link]] a note esistenti e note sorelle dove pertinente)
- "tags" (array di stringhe)
- "related_notes" (array di stringhe — titoli ESATTI di note esistenti correlate, NON lasciare vuoto se ci sono correlazioni)

Rispondi SOLO con il JSON, senza testo aggiuntivo prima o dopo."#);

        prompt
    }

    /// Post-process notes to ensure internal links are present.
    ///
    /// 1. Scans each note's content for exact title matches of existing notes
    ///    and wraps unlinked mentions in `[[]]`.
    /// 2. Cross-links notes generated in the same batch: adds sibling titles
    ///    to `related_notes` when they share at least one tag.
    fn post_process_links(mut notes: Vec<Note>, existing_notes: &[NoteMeta]) -> Vec<Note> {
        // Build a map: title -> filename stem for existing notes
        let existing_links: Vec<(&str, String)> = existing_notes
            .iter()
            .map(|n| {
                let stem = n
                    .filename
                    .strip_suffix(".md")
                    .unwrap_or(&n.filename)
                    .to_string();
                (n.title.as_str(), stem)
            })
            .collect();

        let batch_stems: Vec<String> = notes.iter().map(|n| n.filename_stem()).collect();
        let batch_titles: Vec<String> = notes.iter().map(|n| n.title.clone()).collect();
        let batch_tags: Vec<std::collections::HashSet<String>> = notes
            .iter()
            .map(|n| n.tags.iter().cloned().collect())
            .collect();

        for i in 0..notes.len() {
            // --- Inject [[links]] for existing note titles mentioned in content ---
            for (title, stem) in &existing_links {
                let wiki_link = format!("[[{}]]", stem);
                // Skip if already linked by filename stem
                if notes[i].content.contains(&wiki_link) {
                    continue;
                }
                // Also skip if LLM already linked by title — replace with filename-based link
                let title_link = format!("[[{}]]", title);
                if notes[i].content.contains(&title_link) {
                    notes[i].content = notes[i].content.replace(&title_link, &wiki_link);
                    continue;
                }
                // Replace plain mentions of the title with [[filename]] links
                if notes[i].content.contains(*title) {
                    notes[i].content = notes[i].content.replace(*title, &wiki_link);
                }
            }

            // --- Fix LLM-generated links for sibling notes: replace title-based with filename-based ---
            for j in 0..notes.len() {
                if i == j {
                    continue;
                }
                let title_link = format!("[[{}]]", &batch_titles[j]);
                let stem_link = format!("[[{}]]", &batch_stems[j]);
                if notes[i].content.contains(&title_link) {
                    notes[i].content = notes[i].content.replace(&title_link, &stem_link);
                }
            }

            // --- Cross-link sibling notes from the same batch (using filename stems) ---
            for j in 0..notes.len() {
                if i == j {
                    continue;
                }
                let sibling_stem = &batch_stems[j];

                // Add to related_notes if they share at least one tag
                if !batch_tags[i].is_disjoint(&batch_tags[j])
                    && !notes[i].related_notes.contains(sibling_stem)
                {
                    notes[i].related_notes.push(sibling_stem.clone());
                }
            }

            // --- Convert any title-based related_notes to filename stems ---
            let mut fixed_related: Vec<String> = Vec::new();
            for rel in &notes[i].related_notes {
                // Check if it matches an existing note title → use stem
                if let Some((_, stem)) = existing_links.iter().find(|(t, _)| *t == rel.as_str()) {
                    if !fixed_related.contains(stem) {
                        fixed_related.push(stem.clone());
                    }
                } else if let Some(idx) = batch_titles.iter().position(|t| t == rel) {
                    // It's a sibling title → use its stem
                    if !fixed_related.contains(&batch_stems[idx]) {
                        fixed_related.push(batch_stems[idx].clone());
                    }
                } else {
                    // Already a stem or unknown — keep as-is
                    if !fixed_related.contains(rel) {
                        fixed_related.push(rel.clone());
                    }
                }
            }
            notes[i].related_notes = fixed_related;
        }

        notes
    }

    /// Build a dedicated system prompt for article writing.
    fn build_article_system_prompt(existing_notes: &[NoteMeta]) -> String {
        let mut prompt = String::new();

        if !existing_notes.is_empty() {
            prompt.push_str("## NOTE ESISTENTI NEL SISTEMA\n\n");
            prompt.push_str("Queste sono le note già presenti nel vault. Usa questa lista per i link interni e i related_notes.\n\n");

            for note in existing_notes {
                let stem = note
                    .filename
                    .strip_suffix(".md")
                    .unwrap_or(&note.filename);
                prompt.push_str(&format!("- **{}** (file: `{}`)", note.title, stem));
                if !note.date.is_empty() {
                    prompt.push_str(&format!(" ({})", note.date));
                }
                if !note.tags.is_empty() {
                    prompt.push_str(&format!(" [{}]", note.tags.join(", ")));
                }
                prompt.push('\n');
            }

            prompt.push('\n');
        }

        prompt.push_str(r#"Sei un writer esperto. Il tuo compito è scrivere un articolo completo e ben strutturato sull'argomento fornito.

L'articolo deve avere:
1. Un titolo accattivante e descrittivo
2. Un'introduzione che presenti l'argomento e catturi l'attenzione del lettore
3. Un corpo centrale suddiviso in sezioni con sottotitoli (##) che approfondiscano i vari aspetti
4. Una conclusione che riassuma i punti chiave e offra una riflessione finale
5. Uno stile di scrittura fluido, professionale ma accessibile

Regole:
- Scrivi in modo approfondito e dettagliato, non superficiale
- Usa esempi concreti dove possibile
- Struttura il contenuto con headers (##, ###), elenchi puntati e formattazione Markdown
- Suggerisci 3-5 tag rilevanti. I tag NON devono contenere spazi (usa il trattino `-`)
- Se pertinente, inserisci link a note esistenti usando la sintassi `[[nome file]]`

## LINK INTERNI

Se nel contenuto fai riferimento a un concetto che corrisponde a una nota esistente, racchiudilo in `[[nome file]]` usando il NOME FILE dalla lista delle note esistenti (senza .md).

Popola "related_notes" con i NOMI FILE delle note esistenti tematicamente correlate."#);

        prompt.push_str(r#"

Formato di output: JSON valido con array "notes" contenente UN singolo oggetto con campi:
- "title" (stringa — il titolo dell'articolo)
- "content" (markdown — il testo completo dell'articolo)
- "tags" (array di stringhe)
- "related_notes" (array di stringhe — nomi file di note esistenti correlate)

Rispondi SOLO con il JSON, senza testo aggiuntivo prima o dopo."#);

        prompt
    }

    /// Build the user prompt based on the detected skill.
    fn build_user_prompt(skill_match: &crate::skills::SkillMatch) -> String {
        match &skill_match.skill {
            Skill::Article => {
                format!(
                    "Scrivi un articolo completo sul seguente argomento:\n\n---\n{}\n---",
                    skill_match.content
                )
            }
            Skill::Notes => {
                format!(
                    "Trascrizione del messaggio vocale:\n\n---\n{}\n---\n\nCrea note strutturate da questa trascrizione.",
                    skill_match.content
                )
            }
        }
    }
}

/// Parse a JSON string into a `NotesResponse`, accepting both the standard
/// `{"notes": [...]}` envelope and a bare single-note object `{...}`.
fn parse_notes_response(json_str: &str) -> Result<NotesResponse, serde_json::Error> {
    // Try the expected envelope first.
    if let Ok(r) = serde_json::from_str::<NotesResponse>(json_str) {
        return Ok(r);
    }
    // Fall back: maybe the LLM returned a bare NoteData object (common for articles).
    serde_json::from_str::<NoteData>(json_str).map(|nd| NotesResponse { notes: vec![nd] })
}

/// Strip markdown code fences from an LLM response and return the JSON slice.
///
/// Some models wrap their JSON output in ```json ... ``` even when JSON mode
/// is enabled. This function returns a &str pointing at the raw JSON content.
fn extract_json(s: &str) -> &str {
    log::debug!("{}",s);
    let trimmed = s.trim();
    // Strip opening fence: ```json or ```
    let inner = if let Some(rest) = trimmed.strip_prefix("```json") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("```") {
        rest
    } else {
        return trimmed;
    };
    // Strip the trailing ```
    let inner = inner.trim_start_matches('\n');
    if let Some(json) = inner.strip_suffix("```") {
        json.trim()
    } else {
        inner.trim()
    }
}

#[derive(Debug, Deserialize)]
struct NotesResponse {
    notes: Vec<NoteData>,
}

#[derive(Debug, Deserialize)]
struct NoteData {
    title: String,
    content: String,
    tags: Vec<String>,
    related_notes: Option<Vec<String>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_generate_filename() {
        let note = Note {
            title: "Test Note: Example!".to_string(),
            content: "content".to_string(),
            tags: vec![],
            date: chrono::DateTime::parse_from_rfc3339("2024-01-15T10:30:00Z")
                .unwrap()
                .with_timezone(&Utc),
            source: "voice-memo".to_string(),
            related_notes: vec![],
        };
        let filename = note.generate_filename();
        // Filename is title with unsafe chars removed, preserving spaces
        assert_eq!(filename, "Test Note Example!.md");
        assert!(!filename.contains(':'));
    }

    #[test]
    fn test_filename_stem() {
        let note = Note {
            title: "My Great Note".to_string(),
            content: "content".to_string(),
            tags: vec![],
            date: Utc::now(),
            source: "voice-memo".to_string(),
            related_notes: vec![],
        };
        assert_eq!(note.filename_stem(), "My Great Note");
    }

    #[test]
    fn test_sanitize_tag() {
        assert_eq!(Note::sanitize_tag("machine learning"), "machine-learning");
        assert_eq!(Note::sanitize_tag("rust"), "rust");
        assert_eq!(Note::sanitize_tag("c++/templates"), "c/templates");
        assert_eq!(Note::sanitize_tag("my_tag"), "my_tag");
    }

    #[test]
    fn test_to_markdown_with_related_notes() {
        let note = Note {
            title: "Test".to_string(),
            content: "Some content".to_string(),
            tags: vec!["rust".to_string()],
            date: Utc::now(),
            source: "voice-memo".to_string(),
            related_notes: vec!["Other Note".to_string(), "Another".to_string()],
        };
        let md = note.to_markdown();
        assert!(md.contains("[[Other Note]]"), "should have wiki-link for related note");
        assert!(md.contains("[[Another]]"), "should have wiki-link for related note");
        assert!(md.contains("related:"));
    }

    #[test]
    fn test_build_system_prompt_without_existing() {
        let prompt = NoteGeneratorAgent::build_system_prompt(&[]);
        assert!(!prompt.contains("NOTE ESISTENTI"));
        assert!(prompt.contains("related_notes"));
    }

    #[test]
    fn test_build_system_prompt_with_existing() {
        let existing = vec![NoteMeta {
            title: "Rust Tips".to_string(),
            date: "2024-01-15".to_string(),
            tags: vec!["rust".to_string(), "programming".to_string()],
            filename: "20240115_rust-tips.md".to_string(),
            source: "voice-memo".to_string(),
        }];
        let prompt = NoteGeneratorAgent::build_system_prompt(&existing);
        assert!(prompt.contains("NOTE ESISTENTI NEL SISTEMA"));
        assert!(prompt.contains("Rust Tips"));
        assert!(prompt.contains("rust, programming"));
        // New: verify internal links section is present
        assert!(prompt.contains("LINK INTERNI (OBBLIGATORIO)"));
        assert!(prompt.contains("[[Titolo Nota]]"));
        // Existing notes should appear before the main instructions
        let notes_pos = prompt.find("NOTE ESISTENTI").unwrap();
        let rules_pos = prompt.find("Regole per la creazione").unwrap();
        assert!(notes_pos < rules_pos, "Existing notes should appear before rules");
    }

    #[test]
    fn test_post_process_links_injects_wiki_links_with_filename() {
        let existing = vec![NoteMeta {
            title: "Architettura Microservizi".to_string(),
            date: "2024-01-10".to_string(),
            tags: vec!["architettura".to_string()],
            filename: "Architettura Microservizi.md".to_string(),
            source: "voice-memo".to_string(),
        }];
        let notes = vec![Note {
            title: "API Gateway".to_string(),
            content: "Il pattern API Gateway si integra con Architettura Microservizi per gestire il routing.".to_string(),
            tags: vec!["api".to_string()],
            date: Utc::now(),
            source: "voice-memo".to_string(),
            related_notes: vec![],
        }];

        let result = NoteGeneratorAgent::post_process_links(notes, &existing);
        // Should use filename stem for the wiki-link
        assert!(result[0].content.contains("[[Architettura Microservizi]]"));
        assert!(!result[0].content.contains("[[[["));
    }

    #[test]
    fn test_post_process_links_uses_filename_not_title() {
        // Existing note with old-style filename (different from title)
        let existing = vec![NoteMeta {
            title: "Rust Tips".to_string(),
            date: "2024-01-10".to_string(),
            tags: vec!["rust".to_string()],
            filename: "20240110_rust-tips.md".to_string(),
            source: "voice-memo".to_string(),
        }];
        let notes = vec![Note {
            title: "Appunti".to_string(),
            content: "Vedi Rust Tips per dettagli.".to_string(),
            tags: vec!["rust".to_string()],
            date: Utc::now(),
            source: "voice-memo".to_string(),
            related_notes: vec![],
        }];

        let result = NoteGeneratorAgent::post_process_links(notes, &existing);
        // Should link using filename stem, not title
        assert!(result[0].content.contains("[[20240110_rust-tips]]"));
        assert!(!result[0].content.contains("[[Rust Tips]]"));
    }

    #[test]
    fn test_post_process_replaces_title_link_with_filename_link() {
        let existing = vec![NoteMeta {
            title: "Rust Tips".to_string(),
            date: "2024-01-10".to_string(),
            tags: vec!["rust".to_string()],
            filename: "20240110_rust-tips.md".to_string(),
            source: "voice-memo".to_string(),
        }];
        let notes = vec![Note {
            title: "Appunti".to_string(),
            // LLM generated a title-based link
            content: "Vedi [[Rust Tips]] per dettagli.".to_string(),
            tags: vec!["rust".to_string()],
            date: Utc::now(),
            source: "voice-memo".to_string(),
            related_notes: vec![],
        }];

        let result = NoteGeneratorAgent::post_process_links(notes, &existing);
        // Should replace title-based link with filename-based link
        assert!(result[0].content.contains("[[20240110_rust-tips]]"));
        assert!(!result[0].content.contains("[[Rust Tips]]"));
    }

    #[test]
    fn test_post_process_cross_links_batch_notes_use_filename_stems() {
        let notes = vec![
            Note {
                title: "Nota A".to_string(),
                content: "Contenuto A".to_string(),
                tags: vec!["rust".to_string(), "coding".to_string()],
                date: Utc::now(),
                source: "voice-memo".to_string(),
                related_notes: vec![],
            },
            Note {
                title: "Nota B".to_string(),
                content: "Contenuto B".to_string(),
                tags: vec!["rust".to_string()],
                date: Utc::now(),
                source: "voice-memo".to_string(),
                related_notes: vec![],
            },
            Note {
                title: "Nota C".to_string(),
                content: "Contenuto C".to_string(),
                tags: vec!["unrelated".to_string()],
                date: Utc::now(),
                source: "voice-memo".to_string(),
                related_notes: vec![],
            },
        ];

        let result = NoteGeneratorAgent::post_process_links(notes, &[]);
        // A and B share "rust" tag — should be cross-linked using filename stems
        assert!(result[0].related_notes.contains(&"Nota B".to_string()));
        assert!(result[1].related_notes.contains(&"Nota A".to_string()));
        // C has no shared tags — should not be linked
        assert!(!result[0].related_notes.contains(&"Nota C".to_string()));
        assert!(!result[2].related_notes.contains(&"Nota A".to_string()));
    }
}
