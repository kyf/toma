//! Only the host supplies media. Never open local paths or download URLs here.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use toma_core::{ContentPart, Error, MediaSource, Result};

fn id(s: &str) -> Result<&str> {
    if !s.is_empty()
        && s.len() <= 512
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
    {
        Ok(s)
    } else {
        Err(Error::InvalidInput)
    }
}
fn url(s: &str) -> Result<&str> {
    let u = reqwest::Url::parse(s).map_err(|_| Error::InvalidInput)?;
    if u.scheme() != "https"
        || !u.username().is_empty()
        || u.password().is_some()
        || u.fragment().is_some()
        || s.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(Error::InvalidInput);
    }
    Ok(s)
}
fn data(mime: &str, bytes: &[u8]) -> Result<String> {
    if bytes.is_empty()
        || mime.len() > 128
        || !mime.contains('/')
        || !mime
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-+./".contains(&b))
    {
        return Err(Error::InvalidInput);
    }
    Ok(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
}

pub(super) fn parts(parts: &[ContentPart], responses: bool) -> Result<Value> {
    encode_parts(parts, responses, false)
}
pub(super) fn response_parts(parts: &[ContentPart], ark: bool) -> Result<Value> {
    encode_parts(parts, true, ark)
}
fn encode_parts(parts: &[ContentPart], responses: bool, ark: bool) -> Result<Value> {
    if parts.is_empty() {
        return Err(Error::InvalidInput);
    }
    parts
        .iter()
        .map(|part| encode(part, responses, ark))
        .collect::<Result<Vec<Value>>>()
        .map(Value::Array)
}

fn encode(part: &ContentPart, responses: bool, ark: bool) -> Result<Value> {
    use MediaSource::*;
    Ok(match part {
        ContentPart::Text(s) if s.trim().is_empty() => return Err(Error::InvalidInput),
        ContentPart::Text(s) => json!({"type":if responses {"input_text"} else {"text"},"text":s}),
        ContentPart::Image { source, detail } => {
            let image = match source {
                Url(s) => url(s)?.to_string(),
                FileId(s) if responses => {
                    return Ok(json!({"type":"input_image","file_id":id(s)?,"detail":detail}));
                }
                Bytes { mime, data: bytes }
                    if matches!(
                        mime.as_str(),
                        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
                    ) =>
                {
                    data(mime, bytes)?
                }
                _ => return Err(Error::UnsupportedModel),
            };
            if responses {
                json!({"type":"input_image","image_url":image,"detail":detail})
            } else {
                json!({"type":"image_url","image_url":{"url":image,"detail":detail}})
            }
        }
        ContentPart::File { source, filename } => {
            let mut file = match source {
                FileId(s) => json!({"file_id":id(s)?}),
                Url(s) if responses => json!({"file_url":url(s)?}),
                Bytes { mime, data: bytes } => {
                    let name = filename
                        .as_deref()
                        .filter(|s| {
                            !s.trim().is_empty()
                                && !s.contains(['/', '\\'])
                                && !s.chars().any(char::is_control)
                        })
                        .ok_or(Error::InvalidInput)?;
                    json!({"filename":name,"file_data":data(mime,bytes)?})
                }
                _ => return Err(Error::UnsupportedModel),
            };
            if responses {
                file["type"] = "input_file".into();
                file
            } else {
                json!({"type":"file","file":file})
            }
        }
        ContentPart::Video(FileId(s)) if ark => json!({"type":"input_video","file_id":id(s)?}),
        ContentPart::Video(Url(s)) if ark => json!({"type":"input_video","video_url":url(s)?}),
        ContentPart::Video(Bytes { mime, data: bytes }) if ark && mime.starts_with("video/") => {
            json!({"type":"input_video","video_url":data(mime,bytes)?})
        }
        ContentPart::Audio(Url(s)) if ark => json!({"type":"input_audio","audio_url":url(s)?}),
        ContentPart::Audio(FileId(s)) if responses => {
            json!({"type":"input_audio","file_id":id(s)?})
        }
        ContentPart::Audio(Bytes { mime, data: bytes })
            if mime.starts_with("audio/") && !bytes.is_empty() =>
        {
            if responses {
                json!({"type":"input_audio","audio_url":data(mime,bytes)?})
            } else {
                let format = match mime.as_str() {
                    "audio/wav" => "wav",
                    "audio/mpeg" | "audio/mp3" => "mp3",
                    _ => return Err(Error::UnsupportedModel),
                };
                json!({"type":"input_audio","input_audio":{"data":STANDARD.encode(bytes),"format":format}})
            }
        }
        ContentPart::Video(FileId(s)) if responses => {
            json!({"type":"input_video_reference","execution":"server","file_id":id(s)?})
        }
        _ => return Err(Error::UnsupportedModel),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use toma_core::ImageDetail;
    #[test]
    fn ordered_inputs_have_distinct_chat_and_responses_shapes() -> Result<()> {
        let media = [
            ContentPart::Text("hello".into()),
            ContentPart::Image {
                source: MediaSource::Bytes {
                    mime: "image/png".into(),
                    data: vec![0, 1, 2],
                },
                detail: ImageDetail::Auto,
            },
            ContentPart::Audio(MediaSource::Bytes {
                mime: "audio/wav".into(),
                data: vec![0, 1, 2],
            }),
            ContentPart::File {
                source: MediaSource::FileId("file-1".into()),
                filename: None,
            },
        ];
        let chat = parts(&media, false)?;
        let responses = parts(&media, true)?;
        assert_eq!(chat[0]["type"], "text");
        assert_eq!(responses[0]["type"], "input_text");
        assert_eq!(chat[1]["image_url"]["url"], "data:image/png;base64,AAEC");
        assert_eq!(responses[1]["image_url"], chat[1]["image_url"]["url"]);
        assert_eq!(responses[1]["detail"], "auto");
        assert_eq!(
            chat[2]["input_audio"],
            json!({"data":"AAEC","format":"wav"})
        );
        assert_eq!(responses[2]["audio_url"], "data:audio/wav;base64,AAEC");
        assert_eq!(chat[3]["file"]["file_id"], responses[3]["file_id"]);
        let video = [ContentPart::Video(MediaSource::FileId("file-v".into()))];
        assert_eq!(
            parts(&video, true)?[0],
            json!({"type":"input_video_reference","execution":"server","file_id":"file-v"})
        );
        assert_eq!(parts(&video, false), Err(Error::UnsupportedModel));
        Ok(())
    }
    #[test]
    fn never_fetches_paths_or_silently_drops_media() {
        assert!(parts(&[], true).is_err());
        for s in [
            "file:///tmp/private",
            "http://host",
            "https://name:password@gateway.example/a",
        ] {
            let image = ContentPart::Image {
                source: MediaSource::Url(s.into()),
                detail: ImageDetail::Auto,
            };
            assert!(!format!("{image:?}").contains(s));
            for protocol in [true, false] {
                assert_eq!(
                    parts(std::slice::from_ref(&image), protocol),
                    Err(Error::InvalidInput)
                );
            }
        }
    }
}
