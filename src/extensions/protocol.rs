use anyhow::{Context, Result};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::core::types::ActionItem;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcRequest {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Value,
}

impl RpcRequest {
    pub fn new(id: u64, method: impl Into<String>, params: serde_json::Value) -> Self {
        Self {
            id,
            method: method.into(),
            params,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcResponse {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<ExtensionView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl RpcResponse {
    pub(super) fn validate(self, expected_id: u64) -> Result<Result<ExtensionView, RpcError>> {
        anyhow::ensure!(
            self.id == expected_id,
            "Mismatched JSON-RPC id (expected {expected_id}, got {})",
            self.id
        );
        match (self.result, self.error) {
            (Some(view), None) => Ok(Ok(view)),
            (None, Some(error)) => Ok(Err(error)),
            (None, None) => anyhow::bail!("Extension response omitted both result and error"),
            (Some(_), Some(_)) => {
                anyhow::bail!("Extension response included both result and error")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ExtensionView {
    List {
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        placeholder: Option<String>,
        #[serde(default)]
        items: Vec<ExtensionListItem>,
    },
    Detail {
        title: String,
        markdown: String,
        #[serde(default, with = "action_item_vec_serde")]
        actions: Vec<ActionItem>,
    },
    Form {
        title: String,
        #[serde(default)]
        fields: Vec<FormField>,
        submit_label: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionListItem {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub badge: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_markdown: Option<String>,
    #[serde(default, with = "action_item_vec_serde")]
    pub actions: Vec<ActionItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FormFieldKind {
    Text,
    Password,
    TextArea,
    Checkbox,
    Dropdown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormField {
    pub id: String,
    pub label: String,
    pub kind: FormFieldKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub options: Vec<String>,
}

pub fn encode_ndjson_line<T: Serialize>(msg: &T) -> Result<String> {
    let mut line = serde_json::to_string(msg).context("serialize JSON-RPC message")?;
    line.push('\n');
    Ok(line)
}

pub fn decode_ndjson_line<T: serde::de::DeserializeOwned>(line: &str) -> Result<T> {
    serde_json::from_str(line.trim()).context("deserialize JSON-RPC message")
}

mod action_item_vec_serde {
    use super::*;

    #[derive(Serialize, Deserialize)]
    struct ActionWire {
        id: String,
        title: String,
        #[serde(default)]
        shortcut: String,
        #[serde(default)]
        destructive: bool,
    }

    pub fn serialize<S: Serializer>(
        items: &[ActionItem],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let wire: Vec<ActionWire> = items
            .iter()
            .map(|a| ActionWire {
                id: a.id.clone(),
                title: a.title.clone(),
                shortcut: a.shortcut.clone(),
                destructive: a.destructive,
            })
            .collect();
        wire.serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<ActionItem>, D::Error> {
        let wire = Vec::<ActionWire>::deserialize(deserializer)?;
        Ok(wire
            .into_iter()
            .map(|w| ActionItem {
                id: w.id,
                title: w.title,
                shortcut: w.shortcut,
                destructive: w.destructive,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_validation_requires_the_expected_id_and_one_outcome() {
        let mut response = RpcResponse {
            id: 1,
            result: None,
            error: None,
        };
        assert!(response.clone().validate(1).is_err());
        let error = RpcError {
            code: 7,
            message: "failed".into(),
            data: None,
        };
        response.error = Some(error.clone());
        assert!(response.clone().validate(2).is_err());
        assert_eq!(response.clone().validate(1).unwrap(), Err(error));
        response.result = Some(ExtensionView::List {
            title: "OK".into(),
            placeholder: None,
            items: vec![],
        });
        assert!(response.clone().validate(1).is_err());
        response.error = None;
        assert_eq!(
            response.clone().validate(1).unwrap().unwrap(),
            response.result.unwrap()
        );
    }

    #[test]
    fn roundtrip_rpc_request_and_list_view() {
        let req = RpcRequest::new(1, "query", serde_json::json!({ "text": "rust" }));
        let line = encode_ndjson_line(&req).unwrap();
        assert!(line.ends_with('\n'));
        let decoded_req: RpcRequest = decode_ndjson_line(&line).unwrap();
        assert_eq!(req, decoded_req);

        let resp = RpcResponse {
            id: 1,
            result: Some(ExtensionView::List {
                title: "Crates".into(),
                placeholder: Some("Filter crates...".into()),
                items: vec![ExtensionListItem {
                    id: "slint".into(),
                    title: "slint".into(),
                    subtitle: "Native GUI toolkit".into(),
                    badge: "1.19".into(),
                    icon: Some("📦".into()),
                    preview_markdown: Some("# Slint".into()),
                    actions: vec![ActionItem::new("open", "Open Docs", "Enter")],
                }],
            }),
            error: None,
        };
        let encoded = encode_ndjson_line(&resp).unwrap();
        let decoded: RpcResponse = decode_ndjson_line(&encoded).unwrap();
        assert_eq!(resp, decoded);
    }

    #[test]
    fn roundtrip_detail_form_and_error_responses() {
        let detail = RpcResponse {
            id: 2,
            result: Some(ExtensionView::Detail {
                title: "PR #42".into(),
                markdown: "## Summary\nAll green.".into(),
                actions: vec![
                    ActionItem::new("merge", "Merge PR", "Enter"),
                    ActionItem::destructive("close", "Close PR", "Ctrl+Backspace"),
                ],
            }),
            error: None,
        };
        let d_rt: RpcResponse = decode_ndjson_line(&encode_ndjson_line(&detail).unwrap()).unwrap();
        assert_eq!(detail, d_rt);

        let form = RpcResponse {
            id: 3,
            result: Some(ExtensionView::Form {
                title: "Create Issue".into(),
                fields: vec![
                    FormField {
                        id: "title".into(),
                        label: "Title".into(),
                        kind: FormFieldKind::Text,
                        placeholder: Some("Bug summary".into()),
                        default_value: None,
                        required: true,
                        options: Vec::new(),
                    },
                    FormField {
                        id: "priority".into(),
                        label: "Priority".into(),
                        kind: FormFieldKind::Dropdown,
                        placeholder: None,
                        default_value: Some("P1".into()),
                        required: false,
                        options: vec!["P0".into(), "P1".into(), "P2".into()],
                    },
                ],
                submit_label: "Create".into(),
            }),
            error: None,
        };
        let f_rt: RpcResponse = decode_ndjson_line(&encode_ndjson_line(&form).unwrap()).unwrap();
        assert_eq!(form, f_rt);

        let err = RpcResponse {
            id: 4,
            result: None,
            error: Some(RpcError {
                code: -32000,
                message: "Rate limited".into(),
                data: Some("retry after 60s".into()),
            }),
        };
        let e_rt: RpcResponse = decode_ndjson_line(&encode_ndjson_line(&err).unwrap()).unwrap();
        assert_eq!(err, e_rt);
    }
}
