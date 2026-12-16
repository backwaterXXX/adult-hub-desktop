use super::*;

#[derive(Debug, Deserialize)]
pub struct HandoffCommand {
    pub id: String,
    pub video_id: String,
    pub position_seconds: u32,
}

#[derive(Deserialize)]
struct ReceiveResponse {
    command: Option<HandoffCommand>,
}

impl AdultHubClient {
    pub fn receive_playback(&self, name: &str, busy: bool) -> Result<Option<HandoffCommand>> {
        let response = self
            .attach_auth(self.client.put(self.build_url("/api/v1/handoff/receive")?))
            .timeout(Duration::from_secs(8))
            .json(&serde_json::json!({"name": name, "busy": busy}))
            .send()?;
        Ok(self
            .handle_response::<ReceiveResponse>(response, None)?
            .command)
    }

    pub fn set_handoff_status(&self, id: &str, started: bool) -> Result<()> {
        let endpoint = format!("/api/v1/handoff/receive/{}", crate::urlencoding(id));
        let status = if started { "started" } else { "failed" };
        let response = self
            .attach_auth(self.client.put(self.build_url(&endpoint)?))
            .timeout(Duration::from_secs(8))
            .json(&serde_json::json!({"status": status}))
            .send()?;
        self.handle_response::<serde_json::Value>(response, None)?;
        Ok(())
    }

    pub fn stop_receiving_playback(&self) -> Result<()> {
        let response = self
            .attach_auth(
                self.client
                    .delete(self.build_url("/api/v1/handoff/receive")?),
            )
            .timeout(Duration::from_secs(8))
            .send()?;
        self.handle_response::<serde_json::Value>(response, None)?;
        Ok(())
    }
}
