//! Platform-aware content formatting.
//!
//! Non-LLM formatting baseline. Produces platform-specific text from raw
//! content using `PlatformSpec` constraints (char limit, hashtags, CTA).
//! Thread splitting is handled by [`split_for_platform`].

use postghost::{Content, Platform, PlatformSpec, PlatformVariant};
use serde::Serialize;
use serde_json::json;

/// Result of formatting content for a single platform.
#[derive(Debug, Clone, Serialize)]
pub struct FormatResult {
    /// The variant produced by formatting.
    pub variant: PlatformVariant,
    /// Number of thread segments the formatted text splits into.
    pub segment_count: usize,
}

/// Format raw content into a platform variant using `PlatformSpec` constraints.
///
/// This is the non-LLM baseline. It applies:
/// 1. Truncation or thread-splitting to fit `Platform::char_limit()`
/// 2. Hashtag append (from content tags) if `spec.include_hashtags`
/// 3. Call-to-action append if `spec.include_call_to_action`
///
/// The resulting text is within the platform's char limit if one exists.
pub fn format_content(content: &Content, spec: &PlatformSpec) -> FormatResult {
    let mut text = content.body.clone();

    // Append hashtags derived from content tags.
    if spec.include_hashtags && !content.tags.is_empty() {
        let hashtags: String = content
            .tags
            .iter()
            .map(|t| {
                // Hashtags: alphanumeric only, spaces removed.
                let clean: String = t.chars().filter(|c| c.is_alphanumeric()).collect();
                if clean.is_empty() {
                    String::new()
                } else {
                    format!("#{}", clean)
                }
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !hashtags.is_empty() {
            text = format!("{}\n{}", text, hashtags);
        }
    }

    // Append a call-to-action.
    if spec.include_call_to_action {
        text = format!("{}\n\nRead more →", text);
    }

    // Apply platform-specific splitting/truncation.
    let char_limit = spec.max_length.or_else(|| spec.platform.char_limit());

    let (final_text, segment_count) = match char_limit {
        Some(limit) if spec.platform.supports_threads() => {
            // Thread platform: keep the full formatted text in the variant.
            // Splitting into ordered segments happens at dispatch time
            // (publish_content calls split_for_platform).
            let count = split_text(&text, limit).len().max(1);
            (text, count)
        }
        Some(limit) => {
            // Non-thread platform: truncate to a single segment.
            let seg = split_text(&text, limit)
                .into_iter()
                .next()
                .unwrap_or_default();
            (seg, 1)
        }
        None => (text, 1),
    };

    FormatResult {
        variant: PlatformVariant {
            platform: spec.platform.clone(),
            formatted_text: final_text,
            metadata: json!({
                "segment_count": segment_count,
                "char_limit": char_limit,
            }),
            formatted_at: chrono::Utc::now(),
        },
        segment_count,
    }
}

/// Split text into segments that each fit within `limit` characters.
///
/// Splits on paragraph boundaries first, then sentence boundaries, then
/// hard-wraps on word boundaries as a last resort. A single word longer
/// than `limit` is hard-cut into `limit`-sized chunks. This produces
/// natural thread segments rather than arbitrary mid-word cuts.
///
/// Counts characters (Unicode scalar values), not bytes, matching the
/// documented semantics of `Platform::char_limit()`.
fn split_text(text: &str, limit: usize) -> Vec<String> {
    if text.chars().count() <= limit || limit == 0 {
        return vec![text.to_string()];
    }

    let mut segments = Vec::new();
    let mut current = String::new();

    // Helper: try to push a token (word) onto `current`, flushing if needed.
    // If the token itself is longer than `limit`, hard-cut it into chunks.
    let push_token = |current: &mut String, segments: &mut Vec<String>, token: &str| {
        let token_chars = token.chars().count();
        if current.is_empty() {
            if token_chars <= limit {
                current.push_str(token);
            } else {
                // Hard-cut the oversized token into limit-sized chunks.
                push_hard_cut(segments, current, token, limit);
            }
        } else if current.chars().count() + 1 + token_chars <= limit {
            current.push(' ');
            current.push_str(token);
        } else {
            segments.push(std::mem::take(current));
            // Re-try this token against a fresh segment.
            if token_chars <= limit {
                current.push_str(token);
            } else {
                push_hard_cut(segments, current, token, limit);
            }
        }
    };

    // Split into paragraphs first.
    for paragraph in text.split("\n\n") {
        let para_chars = paragraph.chars().count();
        if !current.is_empty() && current.chars().count() + 2 + para_chars <= limit {
            current.push_str("\n\n");
            current.push_str(paragraph);
            continue;
        }

        if para_chars <= limit && current.is_empty() {
            current.push_str(paragraph);
            continue;
        }

        // Paragraph either doesn't fit or `current` is occupied — split by sentences.
        if !current.is_empty() {
            segments.push(std::mem::take(&mut current));
        }

        for sentence in split_sentences(paragraph) {
            let sent_chars = sentence.chars().count();
            if !current.is_empty() && current.chars().count() + 1 + sent_chars <= limit {
                current.push(' ');
                current.push_str(&sentence);
                continue;
            }

            if sent_chars <= limit && current.is_empty() {
                current.push_str(&sentence);
                continue;
            }

            // Sentence too long — word-wrap.
            if !current.is_empty() {
                segments.push(std::mem::take(&mut current));
            }

            for word in sentence.split_whitespace() {
                push_token(&mut current, &mut segments, word);
            }
        }
    }

    if !current.is_empty() {
        segments.push(current);
    }

    if segments.is_empty() {
        vec![text.to_string()]
    } else {
        segments
    }
}

/// Hard-cut a token longer than `limit` into `limit`-sized char chunks.
/// Completed chunks are pushed onto `segments`; any remainder is left in `current`.
fn push_hard_cut(segments: &mut Vec<String>, current: &mut String, token: &str, limit: usize) {
    let mut buf = String::with_capacity(limit);
    for c in token.chars() {
        if buf.chars().count() == limit {
            segments.push(std::mem::take(&mut buf));
        }
        buf.push(c);
    }
    if !buf.is_empty() {
        current.push_str(&buf);
    }
}

/// Split text into sentences (naive — splits on `. `, `! `, `? `).
fn split_sentences(text: &str) -> Vec<String> {
    let mut sentences = Vec::new();
    let mut current = String::new();

    for word in text.split_whitespace() {
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
        if word.ends_with('.') || word.ends_with('!') || word.ends_with('?') {
            sentences.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        sentences.push(current);
    }
    sentences
}

/// Count how many segments text will be split into for a given limit.
#[cfg(test)]
fn segments_count(text: &str, limit: usize) -> usize {
    if limit == 0 || text.len() <= limit {
        return 1;
    }
    split_text(text, limit).len()
}

/// Split content into thread segments for a specific platform.
///
/// Unlike [`format_content`], this does not apply hashtags or CTA — it
/// only handles character-limit splitting. Use this when you already have
/// formatted text and just need to segment it for dispatch.
///
/// `limit_override` lets the caller supply the effective char limit (e.g.
/// a `max_length` recorded on the variant), so limits set at format time
/// survive to publish-time splitting. Falls back to `platform.char_limit()`.
pub fn split_for_platform(
    text: &str,
    platform: &Platform,
    limit_override: Option<usize>,
) -> Vec<String> {
    let limit = limit_override.or_else(|| platform.char_limit());
    match limit {
        Some(limit) if platform.supports_threads() => split_text(text, limit),
        Some(limit) => {
            // Non-thread platform: truncate to one segment.
            let segments = split_text(text, limit);
            vec![segments.into_iter().next().unwrap_or_default()]
        }
        None => vec![text.to_string()],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use postghost::{ContentFormat, Platform};
    use uuid::Uuid;

    fn make_content(body: &str, tags: &[&str]) -> Content {
        let now = Utc::now();
        Content {
            id: Uuid::new_v4(),
            title: "Test".to_string(),
            body: body.to_string(),
            format: ContentFormat::Markdown,
            tags: tags.iter().map(|s| s.to_string()).collect(),
            created_at: now,
            updated_at: now,
            variants: vec![],
        }
    }

    #[test]
    fn test_format_short_content_twitter() {
        let content = make_content("Hello world", &[]);
        let spec = PlatformSpec {
            platform: Platform::Twitter,
            ..Default::default()
        };
        let result = format_content(&content, &spec);
        assert_eq!(result.variant.formatted_text, "Hello world");
        assert_eq!(result.segment_count, 1);
    }

    #[test]
    fn test_format_with_hashtags() {
        let content = make_content("Hello world", &["rust", "coding"]);
        let spec = PlatformSpec {
            platform: Platform::Twitter,
            include_hashtags: true,
            ..Default::default()
        };
        let result = format_content(&content, &spec);
        assert!(result.variant.formatted_text.contains("#rust"));
        assert!(result.variant.formatted_text.contains("#coding"));
    }

    #[test]
    fn test_format_with_cta() {
        let content = make_content("Hello world", &[]);
        let spec = PlatformSpec {
            platform: Platform::Blog,
            include_call_to_action: true,
            ..Default::default()
        };
        let result = format_content(&content, &spec);
        assert!(result.variant.formatted_text.contains("Read more"));
    }

    #[test]
    fn test_format_truncates_long_content_no_threads() {
        // LinkedIn has a char limit but does NOT support threads.
        let long_body = "A".repeat(5000);
        let content = make_content(&long_body, &[]);
        let spec = PlatformSpec {
            platform: Platform::LinkedIn,
            ..Default::default()
        };
        let result = format_content(&content, &spec);
        assert!(
            result.variant.formatted_text.chars().count() <= 3000,
            "LinkedIn text should be truncated to 3000 chars, got {}",
            result.variant.formatted_text.chars().count()
        );
    }

    #[test]
    fn test_split_text_respects_limit() {
        let text = "A".repeat(100);
        let segments = split_text(&text, 30);
        assert!(segments.len() >= 3);
        for seg in &segments {
            assert!(
                seg.chars().count() <= 30,
                "segment exceeds limit: {} > 30",
                seg.chars().count()
            );
        }
    }

    #[test]
    fn test_split_text_preserves_paragraphs() {
        let text = "First paragraph here.\n\nSecond paragraph here.\n\nThird one.";
        let segments = split_text(text, 50);
        // Should keep paragraphs together when possible.
        assert!(!segments.is_empty());
        for seg in &segments {
            assert!(seg.chars().count() <= 50);
        }
    }

    #[test]
    fn test_split_text_multibyte_no_panic() {
        // Emoji are 4 bytes each. Byte-based split_at would panic on a
        // non-char boundary; char-counting must not.
        let emoji_text = "😀".repeat(100);
        let segments = split_text(&emoji_text, 10);
        assert!(segments.len() >= 10);
        for seg in &segments {
            assert!(
                seg.chars().count() <= 10,
                "emoji segment exceeds char limit: {} > 10",
                seg.chars().count()
            );
        }
    }

    #[test]
    fn test_split_text_mixed_ascii_emoji() {
        // Mixed content must split on char boundaries, not byte boundaries.
        let text = format!("Hello {} world {}", "😀".repeat(20), "🚀".repeat(20));
        let segments = split_text(&text, 15);
        assert!(segments.len() > 1);
        for seg in &segments {
            assert!(seg.chars().count() <= 15);
        }
    }

    #[test]
    fn test_split_for_platform_twitter_threads() {
        let long_text = "A".repeat(600);
        let segments = split_for_platform(&long_text, &Platform::Twitter, None);
        assert!(segments.len() >= 3, "should split into 3+ thread segments");
        for seg in &segments {
            assert!(seg.chars().count() <= 280);
        }
    }

    #[test]
    fn test_split_for_platform_no_limit() {
        let text = "A".repeat(10000);
        let segments = split_for_platform(&text, &Platform::Blog, None);
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0], text);
    }

    #[test]
    fn test_split_for_platform_truncates_non_thread() {
        let long_text = "A".repeat(5000);
        let segments = split_for_platform(&long_text, &Platform::Instagram, None);
        assert_eq!(segments.len(), 1);
        assert!(segments[0].chars().count() <= 2200);
    }

    #[test]
    fn test_hashtag_filter_special_chars() {
        let content = make_content("Hello", &["rust-lang", "hello world!"]);
        let spec = PlatformSpec {
            platform: Platform::Twitter,
            include_hashtags: true,
            ..Default::default()
        };
        let result = format_content(&content, &spec);
        assert!(result.variant.formatted_text.contains("#rustlang"));
        assert!(result.variant.formatted_text.contains("#helloworld"));
    }

    #[test]
    fn test_empty_tags_no_hashtags() {
        let content = make_content("Hello world", &[]);
        let spec = PlatformSpec {
            platform: Platform::Twitter,
            include_hashtags: true,
            ..Default::default()
        };
        let result = format_content(&content, &spec);
        assert!(!result.variant.formatted_text.contains("#"));
    }

    #[test]
    fn test_segments_count_single() {
        assert_eq!(segments_count("short", 100), 1);
    }

    #[test]
    fn test_segments_count_multiple() {
        let text = "A".repeat(100);
        assert!(segments_count(&text, 30) >= 3);
    }

    #[test]
    fn test_split_sentences_basic() {
        let text = "Hello world. This is a test! Is it working?";
        let sentences = split_sentences(text);
        assert_eq!(sentences.len(), 3);
        assert_eq!(sentences[0], "Hello world.");
        assert_eq!(sentences[1], "This is a test!");
        assert_eq!(sentences[2], "Is it working?");
    }
}
