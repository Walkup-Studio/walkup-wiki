use mailer::sender::Mailer;
use std::collections::HashMap;

pub const WORKSPACE_INVITE_TEMPLATE_NAME: &str = "workspace_invite";
pub const WORKSPACE_ACCESS_REQUEST_TEMPLATE_NAME: &str = "workspace_access_request";
pub const WORKSPACE_ACCESS_REQUEST_APPROVED_NOTIFICATION_TEMPLATE_NAME: &str =
  "workspace_access_request_approved_notification";
pub const PAGE_MENTION_NOTIFICATION_TEMPLATE_NAME: &str = "page_mention_notification";

#[derive(Clone)]
pub struct WikiMailer(Mailer);
impl WikiMailer {
  pub async fn new(mut mailer: Mailer) -> Result<Self, anyhow::Error> {
    register_mailer(&mut mailer).await?;
    Ok(Self(mailer))
  }

  pub async fn send_workspace_invite(
    &self,
    email: &str,
    param: WorkspaceInviteMailerParam,
  ) -> Result<(), anyhow::Error> {
    let subject = format!(
      "{} invited you to {} in Walkup Wiki",
      param.username, param.workspace_name
    );
    self
      .0
      .send_email_template(
        Some(param.username.clone()),
        email,
        WORKSPACE_INVITE_TEMPLATE_NAME,
        param,
        &subject,
      )
      .await
      .map(|_| tracing::info!("Sent workspace invite email to {}", email))
      .map_err(|err| {
        tracing::error!(
          "Failed to send workspace invite email to {}: {}",
          email,
          err
        );
        err
      })
  }

  pub async fn send_workspace_access_request(
    &self,
    recipient_name: &str,
    email: &str,
    param: WorkspaceAccessRequestMailerParam,
  ) -> Result<(), anyhow::Error> {
    let subject = format!(
      "{} requested access to {} in Walkup Wiki",
      param.username, param.workspace_name
    );
    self
      .0
      .send_email_template(
        Some(recipient_name.to_string()),
        email,
        WORKSPACE_ACCESS_REQUEST_TEMPLATE_NAME,
        param,
        &subject,
      )
      .await
  }

  pub async fn send_workspace_access_request_approval_notification(
    &self,
    recipient_name: &str,
    email: &str,
    param: WorkspaceAccessRequestApprovedMailerParam,
  ) -> Result<(), anyhow::Error> {
    let subject = "Notification: Workspace access request approved";
    self
      .0
      .send_email_template(
        Some(recipient_name.to_string()),
        email,
        WORKSPACE_ACCESS_REQUEST_APPROVED_NOTIFICATION_TEMPLATE_NAME,
        param,
        subject,
      )
      .await
  }

  pub async fn send_page_mention_notification(
    &self,
    recipient_name: &str,
    email: &str,
    param: &PageMentionNotificationMailerParam,
  ) -> Result<(), anyhow::Error> {
    let subject = format!(
      "{} has mentioned you in {} in Walkup Wiki",
      param.mentioner_name, param.mentioned_page_name
    );
    self
      .0
      .send_email_template(
        Some(recipient_name.to_string()),
        email,
        PAGE_MENTION_NOTIFICATION_TEMPLATE_NAME,
        param,
        &subject,
      )
      .await
  }
}

async fn register_mailer(mailer: &mut Mailer) -> Result<(), anyhow::Error> {
  let workspace_invite_template =
    include_str!("../assets/mailer_templates/build_production/workspace_invitation.html");
  let access_request_template =
    include_str!("../assets/mailer_templates/build_production/access_request.html");
  let access_request_approved_notification_template = include_str!(
    "../assets/mailer_templates/build_production/access_request_approved_notification.html"
  );
  let page_mention_notification_template =
    include_str!("../assets/mailer_templates/build_production/page_mention_notification.html");
  let template_strings = HashMap::from([
    (WORKSPACE_INVITE_TEMPLATE_NAME, workspace_invite_template),
    (
      WORKSPACE_ACCESS_REQUEST_TEMPLATE_NAME,
      access_request_template,
    ),
    (
      WORKSPACE_ACCESS_REQUEST_APPROVED_NOTIFICATION_TEMPLATE_NAME,
      access_request_approved_notification_template,
    ),
    (
      PAGE_MENTION_NOTIFICATION_TEMPLATE_NAME,
      page_mention_notification_template,
    ),
  ]);

  for (template_name, template_string) in template_strings {
    mailer
      .register_template(template_name, template_string)
      .await
      .map_err(|err| anyhow::anyhow!(format!("Failed to register handlebars template: {}", err)))?;
  }

  Ok(())
}

#[derive(serde::Serialize)]
pub struct WorkspaceInviteMailerParam {
  pub user_icon_url: String,
  pub username: String, // Inviter
  pub workspace_name: String,
  pub workspace_icon_url: String,
  pub workspace_member_count: String,
  pub accept_url: String,
}

#[derive(serde::Serialize)]
pub struct WorkspaceAccessRequestMailerParam {
  pub user_icon_url: String,
  pub username: String,
  pub workspace_name: String,
  pub workspace_icon_url: String,
  pub workspace_member_count: i64,
  pub approve_url: String,
}

#[derive(serde::Serialize)]
pub struct WorkspaceAccessRequestApprovedMailerParam {
  pub workspace_name: String,
  pub workspace_icon_url: String,
  pub workspace_member_count: i64,
  pub launch_workspace_url: String,
}

#[derive(serde::Serialize)]
pub struct PageMentionNotificationMailerParam {
  pub workspace_name: String,
  pub mentioned_page_name: String,
  pub mentioner_icon_url: String,
  pub mentioner_name: String,
  pub mentioned_page_url: String,
  pub mentioned_at: String,
}

#[cfg(test)]
mod tests {
  use super::{
    Mailer, PageMentionNotificationMailerParam, WikiMailer, PAGE_MENTION_NOTIFICATION_TEMPLATE_NAME,
  };

  #[tokio::test]
  async fn page_mention_uses_the_mentioned_page_url() {
    let mailer = Mailer::new(
      "test".into(),
      "test@example.test".into(),
      "test".to_string().into(),
      "127.0.0.1",
      25,
      "none",
    )
    .await
    .unwrap();
    let wiki_mailer = WikiMailer::new(mailer).await.unwrap();

    for (url, expected_href) in [
      (
        "https://wiki.example.test/app/workspace/page",
        "https://wiki.example.test/app/workspace/page",
      ),
      (
        "https://wiki.example.test/app/workspace/page?blockId=mentioned-block",
        "https://wiki.example.test/app/workspace/page?blockId&#x3D;mentioned-block",
      ),
    ] {
      let params = PageMentionNotificationMailerParam {
        workspace_name: "Fixture workspace".into(),
        mentioned_page_name: "Fixture page".into(),
        mentioner_icon_url: "https://wiki.example.test/wiki.svg".into(),
        mentioner_name: "Fixture user".into(),
        mentioned_page_url: url.into(),
        mentioned_at: "Dec 9, 2026, 4:00 PM (UTC)".into(),
      };
      let html = wiki_mailer
        .0
        .render(PAGE_MENTION_NOTIFICATION_TEMPLATE_NAME, &params)
        .unwrap();
      assert!(html.contains(&format!("href=\"{expected_href}\"")));
      assert!(html.contains("Go to page"));
    }
  }
}
