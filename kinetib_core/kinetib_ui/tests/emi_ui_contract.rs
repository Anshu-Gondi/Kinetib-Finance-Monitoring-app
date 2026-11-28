use std::fs;

#[test]
fn emi_page_exposes_the_complete_presentation_workflow() {
    let page = fs::read_to_string("ui/pages/app/EmiPage.slint").unwrap();
    let create_form = fs::read_to_string("ui/pages/app/EmiCreateForm.slint").unwrap();
    for required in [
        "callback refresh-requested()",
        "callback account-selected(string)",
        "callback create-account-requested",
        "callback installment-selected(string)",
        "callback payment-source-selected(string)",
        "callback payment-requested",
        "callback prepayment-requested",
        "callback reversal-requested",
        "callback budget-assignment-requested",
        "Repayment schedule",
        "Principal prepayment & schedule recast",
        "Reverse a payment allocation",
        "Budget commitment",
        "root.reversal-fees,\n                                root.reversal-reason",
    ] {
        assert!(
            page.contains(required),
            "missing EMI UI contract: {required}"
        );
    }
    assert!(!page.to_lowercase().contains("sqlx"));
    assert!(!page.to_lowercase().contains("sqlite"));
    assert!(!page.to_lowercase().contains("postgres"));
    assert!(page.contains("EmiCreateForm"));
    assert!(create_form.contains("callback create-requested"));
    assert_eq!(
        page.matches("if root.width < 560px: VerticalLayout {")
            .count()
            + create_form
                .matches("if root.width < 560px: VerticalLayout {")
                .count(),
        page.matches("if root.width >= 560px: HorizontalLayout {")
            .count()
            + create_form
                .matches("if root.width >= 560px: HorizontalLayout {")
                .count(),
        "mobile and wide-screen layouts must remain paired",
    );
}

#[test]
fn emi_models_are_typed_and_shared_through_the_responsive_page_tree() {
    let page = fs::read_to_string("ui/pages/app/EmiPage.slint").unwrap();
    let page_area = fs::read_to_string("ui/pages/app/PageArea.slint").unwrap();
    let main = fs::read_to_string("ui/main.slint").unwrap();
    for model in ["EmiAccountRow", "EmiInstallmentRow", "EmiPaymentSourceRow"] {
        assert!(page.contains(&format!("export struct {model}")));
        assert!(page_area.contains(&format!("property <[{model}]>")));
        assert!(main.contains(&format!("property <[{model}]>")));
    }
    for property in [
        "emi-account-rows",
        "emi-installment-rows",
        "emi-payment-source-rows",
        "emi-selected-account-id",
    ] {
        assert_eq!(
            main.matches(&format!("{property} <=> root.{property};"))
                .count(),
            2
        );
    }
}

#[test]
fn emi_model_adapter_consumes_vectors_and_uses_only_reference_counted_model_ownership() {
    let adapter = fs::read_to_string("src/emi_models.rs").unwrap();
    assert!(adapter.contains("Vec<EmiAccountRow>"));
    assert!(adapter.contains("Rc::new(VecModel::from(rows)).into()"));
    assert!(!adapter.contains("rows.clone()"));
    assert!(!adapter.contains("to_vec()"));
    assert!(!adapter.contains("Arc<Mutex"));
}

#[test]
fn native_and_browser_controllers_share_the_same_emi_ui_action_boundary() {
    let native = fs::read_to_string("src/controller/native.rs").unwrap();
    let browser = fs::read_to_string("src/controller/browser.rs").unwrap();
    let shared = fs::read_to_string("src/controller/emi.rs").unwrap();
    assert!(native.contains("super::emi::attach_emi_preview(window)"));
    assert!(browser.contains("super::emi::attach_emi_preview(window)"));
    for action in [
        "on_emi_refresh_requested",
        "on_emi_create_account_requested",
        "on_emi_payment_requested",
        "on_emi_prepayment_requested",
        "on_emi_reversal_requested",
        "on_emi_budget_assignment_requested",
    ] {
        assert!(shared.contains(action), "missing action handler: {action}");
    }
    assert!(shared.contains("No payment was posted"));
    assert!(shared.contains("No prepayment was posted"));
}

#[test]
fn existing_cross_platform_slint_feature_boundaries_remain_present() {
    let manifest = fs::read_to_string("Cargo.toml").unwrap();
    assert!(manifest.contains("backend-android-activity-06"));
    assert!(manifest.contains("target_arch = \"wasm32\""));
    assert!(manifest.contains("target_os = \"ios\""));
    assert!(manifest.contains("renderer-skia"));
    assert!(manifest.contains("backend-winit"));
    assert!(manifest.contains("renderer-femtovg"));
}
