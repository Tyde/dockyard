use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_HEADER_BYTES: usize = 8 * 1024;
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Read one JSON-RPC message using the LSP Content-Length framing.
pub(super) async fn read(input: &mut (impl AsyncBufRead + Unpin)) -> std::io::Result<Value> {
    let mut header = Vec::new();
    let mut content_length = None;
    loop {
        let mut line = Vec::new();
        loop {
            if header.len() + line.len() >= MAX_HEADER_BYTES {
                return Err(invalid_data("LSP headers exceed the size limit"));
            }
            let byte = input.read_u8().await?;
            line.push(byte);
            if byte == b'\n' {
                break;
            }
        }
        header.extend_from_slice(&line);
        let line = line.strip_suffix(b"\n").unwrap_or(&line);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            break;
        }
        let line = std::str::from_utf8(line).map_err(|_| invalid_data("invalid LSP header"))?;
        let Some((name, value)) = line.split_once(':') else {
            return Err(invalid_data("malformed LSP header"));
        };
        if name.trim().eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return Err(invalid_data("duplicate Content-Length header"));
            }
            let length = value
                .trim()
                .parse::<usize>()
                .map_err(|_| invalid_data("invalid Content-Length header"))?;
            if length > MAX_BODY_BYTES {
                return Err(invalid_data("LSP message exceeds the size limit"));
            }
            content_length = Some(length);
        }
    }

    let length = content_length.ok_or_else(|| invalid_data("missing Content-Length header"))?;
    let mut body = vec![0; length];
    input.read_exact(&mut body).await?;
    serde_json::from_slice(&body)
        .map_err(|error| invalid_data(format!("invalid JSON-RPC body: {error}")))
}

/// Write one JSON-RPC message and flush the stdio stream.
pub(super) async fn write(
    output: &mut (impl AsyncWrite + Unpin),
    message: &Value,
) -> std::io::Result<()> {
    let body = serde_json::to_vec(message)
        .map_err(|error| invalid_data(format!("could not encode JSON-RPC message: {error}")))?;
    if body.len() > MAX_BODY_BYTES {
        return Err(invalid_data("LSP message exceeds the size limit"));
    }
    output
        .write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
        .await?;
    output.write_all(&body).await?;
    output.flush().await
}

fn invalid_data(message: impl Into<String>) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message.into())
}

#[cfg(test)]
mod tests {
    use super::{read, write};
    use serde_json::json;
    use tokio::io::{AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn unicode_message_round_trips() {
        let expected =
            json!({"jsonrpc":"2.0", "method":"textDocument/didOpen", "params":{"text":"café 🦀"}});
        let (mut writer, reader) = tokio::io::duplex(1024);
        write(&mut writer, &expected).await.unwrap();
        let mut reader = BufReader::new(reader);
        assert_eq!(read(&mut reader).await.unwrap(), expected);
    }

    #[tokio::test]
    async fn reads_consecutive_messages_then_eof() {
        let (mut writer, reader) = tokio::io::duplex(1024);
        let first = json!({"id":1,"method":"initialize"});
        let second = json!({"id":2,"method":"shutdown"});
        write(&mut writer, &first).await.unwrap();
        write(&mut writer, &second).await.unwrap();
        writer.shutdown().await.unwrap();
        let mut reader = BufReader::new(reader);
        assert_eq!(read(&mut reader).await.unwrap(), first);
        assert_eq!(read(&mut reader).await.unwrap(), second);
        assert_eq!(
            read(&mut reader).await.unwrap_err().kind(),
            std::io::ErrorKind::UnexpectedEof
        );
    }

    #[tokio::test]
    async fn rejects_invalid_and_oversized_frames() {
        let (mut writer, reader) = tokio::io::duplex(128);
        writer
            .write_all(b"Content-Length: nope\r\n\r\n")
            .await
            .unwrap();
        let mut reader = BufReader::new(reader);
        assert_eq!(
            read(&mut reader).await.unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );

        let (mut writer, reader) = tokio::io::duplex(128);
        writer
            .write_all(b"Content-Length: 16777217\r\n\r\n")
            .await
            .unwrap();
        let mut reader = BufReader::new(reader);
        assert_eq!(
            read(&mut reader).await.unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
    }
}
