use std::io::{Cursor, Write};

use harness_core::{HarnessError, PlanId};
use harness_policy::Redactor;
use harness_workflow::{
    DEFAULT_MAX_INTAKE_FILE_BYTES, IntakeFileDisposition, ParsedSheet, build_minimal_pdf_bytes,
    init_to_create_workspace, inspect_to_create, parse_docx_bytes, parse_pdf_bytes,
    parse_xlsx_bytes, write_docx_bytes, write_xlsx_bytes,
};
use uuid::Uuid;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

#[test]
fn xlsx_docx_and_pdf_round_trip_and_block_macros_xxe_and_scripts() {
    // 1. Editable XLSX write -> read round-trip
    let sheet = ParsedSheet {
        name: "Backlog".into(),
        rows: vec![
            vec!["ID".into(), "Title".into(), "Priority".into()],
            vec!["REQ-001".into(), "Auth & RBAC".into(), "P0".into()],
        ],
    };
    let xlsx_bytes = write_xlsx_bytes(&[sheet]).unwrap();
    let parsed_xlsx = parse_xlsx_bytes(&xlsx_bytes).unwrap();
    assert_eq!(
        parsed_xlsx.sheets[0].rows[0],
        vec!["ID", "Title", "Priority"]
    );
    assert_eq!(
        parsed_xlsx.sheets[0].rows[1],
        vec!["REQ-001", "Auth & RBAC", "P0"]
    );

    // 2. Editable DOCX write -> read round-trip
    let docx_bytes = write_docx_bytes(
        "OhMyFAVE Architecture Spec",
        &[
            "Section 1: Rust Control Plane".into(),
            "Section 2: Scoped Specialists".into(),
        ],
    )
    .unwrap();
    let parsed_docx = parse_docx_bytes(&docx_bytes).unwrap();
    assert_eq!(parsed_docx.paragraphs.len(), 3);
    assert_eq!(parsed_docx.paragraphs[0], "OhMyFAVE Architecture Spec");
    assert_eq!(parsed_docx.paragraphs[2], "Section 2: Scoped Specialists");

    // 3. Minimal PDF extraction
    let pdf_bytes = build_minimal_pdf_bytes(&["REQ-010 User Dashboard", "AC-010 Loads cleanly"]);
    let parsed_pdf = parse_pdf_bytes(&pdf_bytes).unwrap();
    assert!(parsed_pdf.text.contains("REQ-010 User Dashboard"));
    assert!(parsed_pdf.text.contains("AC-010 Loads cleanly"));

    // 4. Reject macro-enabled OOXML (`vbaProject.bin`), XXE DTDs, and PDF JavaScript
    let mut macro_buf = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut macro_buf);
        zw.start_file("xl/vbaProject.bin", SimpleFileOptions::default())
            .unwrap();
        zw.write_all(b"VBA-MACRO").unwrap();
        zw.finish().unwrap();
    }
    assert!(matches!(
        parse_xlsx_bytes(&macro_buf.into_inner()),
        Err(HarnessError::PolicyDenied(_))
    ));

    let mut xxe_buf = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut xxe_buf);
        zw.start_file("word/document.xml", SimpleFileOptions::default())
            .unwrap();
        zw.write_all(
            br#"<?xml version="1.0"?><!DOCTYPE foo [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><w:document/>"#,
        )
        .unwrap();
        zw.finish().unwrap();
    }
    assert!(matches!(
        parse_docx_bytes(&xxe_buf.into_inner()),
        Err(HarnessError::PolicyDenied(_))
    ));

    let evil_pdf =
        b"%PDF-1.4\n1 0 obj << /OpenAction << /S /JavaScript /JS (app.alert(1)) >> >> endobj";
    assert!(matches!(
        parse_pdf_bytes(evil_pdf),
        Err(HarnessError::PolicyDenied(_))
    ));

    // 5. Wire into inspect_to_create: valid .xlsx/.docx/.pdf accepted & framed with secrets redacted!
    let tmp = std::env::temp_dir().join(format!("harness-doc-intake-{}", Uuid::new_v4()));
    let tc = init_to_create_workspace(&tmp).unwrap();
    std::fs::write(tc.join("requests/plan.xlsx"), &xlsx_bytes).unwrap();
    std::fs::write(tc.join("requests/spec.docx"), &docx_bytes).unwrap();
    std::fs::write(tc.join("examples/brief.pdf"), &pdf_bytes).unwrap();
    std::fs::write(tc.join("examples/bad.pdf"), evil_pdf).unwrap();

    let preview = inspect_to_create(
        &tmp,
        &PlanId::new("plan-docs").unwrap(),
        DEFAULT_MAX_INTAKE_FILE_BYTES,
        &Redactor::new(),
    )
    .unwrap();

    for accepted_path in [
        "to-create/requests/plan.xlsx",
        "to-create/requests/spec.docx",
        "to-create/examples/brief.pdf",
    ] {
        let rec = preview
            .files
            .iter()
            .find(|f| f.relative_path == accepted_path)
            .unwrap();
        assert!(matches!(
            rec.disposition,
            IntakeFileDisposition::Accepted { .. }
        ));
        assert!(
            rec.untrusted_content
                .as_deref()
                .unwrap()
                .starts_with("[UNTRUSTED_DATA ")
        );
    }

    let bad = preview
        .files
        .iter()
        .find(|f| f.relative_path == "to-create/examples/bad.pdf")
        .unwrap();
    assert!(matches!(
        bad.disposition,
        IntakeFileDisposition::Rejected { .. }
    ));

    let _ = std::fs::remove_dir_all(&tmp);
}
