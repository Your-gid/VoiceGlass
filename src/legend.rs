use std::collections::HashSet;
use std::io::{Cursor, Read};

pub const MAX_LEGEND_CHARS: usize = 60_000;

/// Extract plain text from PDF, DOCX, JSON, HTML/XML, or any UTF-8 text document,
/// then compress and deduplicate it for low-token Gemini Live context.
pub fn extract_and_compress(name: &str, bytes: &[u8]) -> Result<String, String> {
    let ext = name
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();

    let raw = match ext.as_str() {
        "pdf" => pdf_extract::extract_text_from_mem(bytes)
            .map_err(|e| format!("PDF parse error: {e}"))?,
        "docx" => extract_docx_text(bytes)?,
        "json" => {
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(bytes) {
                serde_json::to_string_pretty(&v).unwrap_or_else(|_| String::from_utf8_lossy(bytes).into_owned())
            } else {
                String::from_utf8_lossy(bytes).into_owned()
            }
        }
        "html" | "htm" | "xml" => strip_markup(&String::from_utf8_lossy(bytes)),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    };

    let compressed = compress_text(&raw, MAX_LEGEND_CHARS);
    if compressed.is_empty() {
        return Err("No readable text found in the uploaded file.".into());
    }
    Ok(compressed)
}

fn extract_docx_text(bytes: &[u8]) -> Result<String, String> {
    let reader = Cursor::new(bytes);
    let mut archive = zip::ZipArchive::new(reader).map_err(|e| format!("DOCX zip error: {e}"))?;
    let mut xml = String::new();
    let mut file = archive
        .by_name("word/document.xml")
        .map_err(|_| "DOCX missing word/document.xml".to_string())?;
    file.read_to_string(&mut xml)
        .map_err(|e| format!("DOCX read error: {e}"))?;

    let xml = xml
        .replace("</w:p>", "\n")
        .replace("</w:tr>", "\n")
        .replace("<w:br/>", "\n")
        .replace("<w:br />", "\n")
        .replace("<w:tab/>", " ")
        .replace("<w:tab />", " ");
    Ok(strip_markup(&xml))
}

fn strip_markup(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}

pub fn compress_text(raw: &str, max_chars: usize) -> String {
    let mut seen: HashSet<String> = HashSet::new();
    let mut lines: Vec<String> = Vec::new();
    let mut prev_blank = true;

    for orig in raw.lines() {
        let collapsed: String = orig
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let trimmed = collapsed.trim();
        if trimmed.is_empty() {
            if !prev_blank {
                lines.push(String::new());
                prev_blank = true;
            }
            continue;
        }
        // Skip boilerplate PDF page markers and decorative separators
        let lower = trimmed.to_ascii_lowercase();
        if (lower.contains("page ") && lower.contains(" of ") && trimmed.len() < 80)
            || trimmed.chars().all(|c| "-_=─═•·|".contains(c))
        {
            continue;
        }
        // Deduplicate repeated long headers/footers across pages
        let norm_key = trimmed.to_lowercase();
        if trimmed.len() >= 24 && !seen.insert(norm_key) {
            continue;
        }
        lines.push(trimmed.to_string());
        prev_blank = false;
    }

    let mut joined = lines.join("\n").trim().to_string();
    if joined.chars().count() > max_chars {
        let truncated: String = joined.chars().take(max_chars).collect();
        joined = format!("{truncated}\n...[truncated]");
    }
    joined
}

/// Ultra-fast (<0.1ms) per-question retriever: always includes the core profile header
/// plus the highest-scoring paragraphs matching the current question/context, capped at max_chars.
pub fn build_legend_snippet(full_legend: &str, query: &str, max_chars: usize) -> String {
    let text = full_legend.trim();
    if text.is_empty() || max_chars == 0 {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        return text.to_string();
    }

    // Split into clean paragraph/section blocks
    let mut blocks: Vec<&str> = Vec::new();
    for part in text.split("\n\n") {
        let p = part.trim();
        if !p.is_empty() {
            blocks.push(p);
        }
    }
    if blocks.is_empty() {
        return text.chars().take(max_chars).collect();
    }

    // Always include the opening profile/header blocks (~1000 chars)
    let header_budget = (max_chars * 4) / 10;
    let mut selected_indices: Vec<usize> = Vec::new();
    let mut used = 0usize;
    let mut first_body = 0usize;
    for (i, b) in blocks.iter().enumerate() {
        let blen = b.chars().count();
        if used + blen <= header_budget || i == 0 {
            selected_indices.push(i);
            used += blen + 2;
            first_body = i + 1;
        } else {
            break;
        }
    }

    // Extract lowercase query keywords (>= 3 chars)
    let stop: HashSet<&str> = [
        "как", "что", "чем", "где", "когда", "зачем", "почему", "какой", "какие", "какая",
        "для", "или", "это", "все", "его", "её", "она", "они", "мы", "вы", "вас", "вам",
        "при", "про", "над", "под", "без", "уже", "еще", "ещё", "так", "тут", "там", "если",
        "the", "and", "for", "with", "that", "this", "from", "are", "was", "have", "you", "your",
        "what", "how", "why", "when", "where", "which", "can", "will", "about",
    ]
    .into_iter()
    .collect();

    let mut q_words: HashSet<String> = HashSet::new();
    for tok in query.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-') {
        let w = tok.to_lowercase();
        if w.chars().count() >= 3 && !stop.contains(w.as_str()) {
            q_words.insert(w);
        }
    }

    // Score remaining blocks by keyword overlap (prefix match helps Russian declensions!)
    let mut scored: Vec<(usize, usize)> = Vec::new();
    for (i, b) in blocks.iter().enumerate().skip(first_body) {
        let b_low = b.to_lowercase();
        let mut score = 0usize;
        for kw in &q_words {
            let stem_len = kw.chars().count().min(if kw.chars().count() > 5 { kw.chars().count() - 2 } else { kw.chars().count() });
            let stem: String = kw.chars().take(stem_len).collect();
            if b_low.contains(kw.as_str()) {
                score += 3;
            } else if stem_len >= 4 && b_low.contains(stem.as_str()) {
                score += 1;
            }
        }
        if score > 0 {
            scored.push((i, score));
        }
    }
    scored.sort_by(|a, b| b.1.cmp(&a.1));

    for (i, _sc) in scored {
        let blen = blocks[i].chars().count();
        if used + blen + 2 <= max_chars {
            selected_indices.push(i);
            used += blen + 2;
        }
    }

    // Preserve natural reading order
    selected_indices.sort_unstable();
    let mut out = String::with_capacity(used);
    for idx in selected_indices {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(blocks[idx]);
    }
    out
}
