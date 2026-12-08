use super::*;
use std::fs;

#[tokio::test]
async fn inline_command_output_masks_credentials_and_preserves_other_bytes() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let ssh_path = "/Users/fixture-user/.ssh/id_ed25519";
    let input = concat!(
        "disk-space\t中文  \r\n{\"key\":\"sk-test-inline\"}, sk-ant-test-inline!\n",
        "aUtHoRiZaTiOn:\tBeArEr   fake.JWT_1~+/==\r\n",
        "{\"Authorization\": \"Bearer fake.json\"}\nBearer of good news.\n",
        "OPENAI_API_KEY=sk-test-env-content\nDB_PASSWORD=fixture-env-password\n",
        "SSH key at /Users/fixture-user/.ssh/id_ed25519\n"
    );
    fs::write(fixture.ctx.workspace.join("report"), input)?;
    let result = fixture.run(command(&["cat", "report"])).await?;
    let expected = concat!(
        "exit_code: 0\ndisk-space\t中文  \r\n{\"key\":\"[REDACTED]\"}, [REDACTED]!\n",
        "aUtHoRiZaTiOn:\tBeArEr   [REDACTED]\r\n",
        "{\"Authorization\": \"Bearer [REDACTED]\"}\nBearer of good news.\n",
        "OPENAI_API_KEY=[REDACTED]\nDB_PASSWORD=[REDACTED]\n",
        "SSH key at <ssh-path>\n"
    );
    assert!(!result.is_error && result.artifact_id.is_none());
    assert!(result.content == expected, "inline output mismatch");
    assert!(!result.content.contains("sk-test-env-content"));
    assert!(!result.content.contains("fixture-env-password"));
    assert!(!result.content.contains(ssh_path));
    Ok(())
}

#[tokio::test]
async fn command_artifact_masks_credentials_across_read_and_capture_boundaries() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let prefix = " ".repeat(8190);
    let header = "\r\nAuthorization: Bearer ";
    let key = "sk-test-artifact";
    let bearer = "fake.JWT_1~+/==";
    // Only the prefix and first value byte of the final key fit in the 1 MiB capture.
    let middle =
        " ".repeat(1024 * 1024 - prefix.len() - key.len() - header.len() - bearer.len() - 4);
    let input = format!("{prefix}{key}{header}{bearer}{middle}sk-test-tail");
    fs::write(fixture.ctx.workspace.join("report"), input)?;
    let result = fixture.run(command(&["cat", "report"])).await?;
    let id = result
        .artifact_id
        .ok_or_else(|| io::Error::other("expected an artifact"))?;
    assert!(!result.is_error && !result.content.contains(key) && !result.content.contains(bearer));
    let expected = format!(
        "exit_code: 0\noutput_truncated: true\n{prefix}[REDACTED]{header}[REDACTED]{middle}[REDACTED]"
    );
    let mut content = String::new();
    loop {
        let page = completed(
            fixture
                .invoke(ToolCall {
                    id: new_tool_id(),
                    name: "read_artifact".into(),
                    args: json!({"id": id, "offset": content.len(), "limit": 65536}),
                    provider_state: None,
                })
                .await,
        )?;
        assert!(!page.is_error);
        if page.content.is_empty() {
            break;
        }
        content.push_str(&page.content);
    }
    assert!(content == expected, "artifact bytes mismatch");
    Ok(())
}
