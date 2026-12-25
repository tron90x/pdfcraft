//! Automation handlers for the Personal Admin Pack (`personal_*` tools).

use pdfcraft_engine::personal::{ProtectIdOptions, apply_protect_id};
use serde_json::{Value, json};

use crate::Automation;
use crate::error::{Result, ToolError, failed};
use crate::json::{Args, summary};

impl Automation {
    pub(crate) fn personal_protect_id(&mut self, a: &Args) -> Result<Value> {
        let id = self.doc(a)?.id;
        let reason = a.str("reason")?.trim().to_owned();
        if reason.is_empty() {
            return Err(ToolError::InvalidArgs("reason must not be empty".into()));
        }
        let defaults = ProtectIdOptions::default();
        let opacity = match a.opt_num("opacity")? {
            Some(o) if !(0.0..=1.0).contains(&o) => {
                return Err(ToolError::InvalidArgs(format!("opacity must be between 0 and 1, got {o}")));
            }
            Some(o) => o as f32,
            None => defaults.opacity,
        };
        let opts = ProtectIdOptions {
            reason,
            include_date: a.opt_bool("include_date")?.unwrap_or(defaults.include_date),
            opacity,
            font_size: defaults.font_size,
            strip_hidden: a.opt_bool("strip_hidden")?.unwrap_or(defaults.strip_hidden),
            flatten: a.opt_bool("flatten")?.unwrap_or(defaults.flatten),
        };

        let report = apply_protect_id(&mut self.session, id, &opts).map_err(failed)?;
        let doc = self.doc(a)?;
        let mut out = summary(doc);
        out["pages"] = json!(report.pages);
        out["watermarks_applied"] = json!(report.watermarks_applied);
        out["sanitized"] = json!(report.sanitized);
        out["flattened"] = json!(report.flattened);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use crate::{Automation, Content};
    use serde_json::json;

    #[test]
    fn personal_protect_id_tool_applies_watermarks_and_returns_report() {
        let dir = tempfile::tempdir().unwrap();
        let pdf_path = dir.path().join("id.pdf");
        let mut doc = pdfcraft_cos::Document::new_empty();
        let pages_ref = doc.add(pdfcraft_cos::Object::Dict(pdfcraft_cos::Dict::new()));
        let mut page = pdfcraft_cos::Dict::new();
        page.set(b"Type".to_vec(), pdfcraft_cos::Object::name("Page"));
        page.set(b"Parent".to_vec(), pdfcraft_cos::Object::Ref(pages_ref));
        page.set(
            b"MediaBox".to_vec(),
            pdfcraft_cos::Object::Array(vec![
                pdfcraft_cos::Object::Int(0),
                pdfcraft_cos::Object::Int(0),
                pdfcraft_cos::Object::Int(595),
                pdfcraft_cos::Object::Int(842),
            ]),
        );
        let page_ref = doc.add(pdfcraft_cos::Object::Dict(page));
        let mut pages = pdfcraft_cos::Dict::new();
        pages.set(b"Type".to_vec(), pdfcraft_cos::Object::name("Pages"));
        pages.set(b"Kids".to_vec(), pdfcraft_cos::Object::Array(vec![pdfcraft_cos::Object::Ref(page_ref)]));
        pages.set(b"Count".to_vec(), pdfcraft_cos::Object::Int(1));
        doc.set(pages_ref, pdfcraft_cos::Object::Dict(pages));
        let mut catalog = pdfcraft_cos::Dict::new();
        catalog.set(b"Type".to_vec(), pdfcraft_cos::Object::name("Catalog"));
        catalog.set(b"Pages".to_vec(), pdfcraft_cos::Object::Ref(pages_ref));
        let root_ref = doc.add(pdfcraft_cos::Object::Dict(catalog));
        doc.trailer_mut().set(b"Root".to_vec(), pdfcraft_cos::Object::Ref(root_ref));
        let bytes = pdfcraft_cos::write_full(&doc, &pdfcraft_cos::SaveOptions::default()).unwrap();
        std::fs::write(&pdf_path, bytes).unwrap();

        let mut auto = Automation::new();
        let opened = auto.call("doc_open", &json!({ "path": pdf_path.to_string_lossy() })).unwrap();
        let doc_id = match &opened[0] {
            Content::Json(v) => v["doc"].as_u64().unwrap(),
            _ => panic!("expected json"),
        };

        let res = auto
            .call(
                "personal_protect_id",
                &json!({
                    "doc": doc_id,
                    "reason": "Location appartement",
                    "include_date": false,
                    "opacity": 0.3,
                    "strip_hidden": true,
                    "flatten": true
                }),
            )
            .unwrap();
        let Content::Json(v) = &res[0] else {
            panic!("expected json");
        };
        assert_eq!(v["pages"], 1);
        assert_eq!(v["watermarks_applied"], 9);
        assert_eq!(v["sanitized"], true);
        assert_eq!(v["flattened"], true);
    }
}
