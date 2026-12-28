use std::ffi::c_void;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, Sel};
use objc2::{declare_class, msg_send, msg_send_id, mutability, sel, ClassType, DeclaredClass};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBox, NSBoxType, NSButton, NSColor, NSFont, NSImage, NSImageView,
    NSLayoutAttribute, NSLayoutConstraint, NSLayoutConstraintOrientation, NSPopUpButton,
    NSScrollView, NSStackView, NSSwitch, NSTextField, NSUserInterfaceLayoutOrientation, NSView,
};
use objc2_foundation::{
    ns_string, MainThreadMarker, NSArray, NSPoint, NSProcessInfo, NSRect, NSSize, NSString,
};

use crate::macos_ui::BlipAppKitController;

declare_class!(
    struct FlippedDocView;

    unsafe impl ClassType for FlippedDocView {
        type Super = NSView;
        type Mutability = mutability::MainThreadOnly;
        const NAME: &'static str = "BlipFlippedDocView";
    }

    impl DeclaredClass for FlippedDocView {}

    unsafe impl FlippedDocView {
        #[method(isFlipped)]
        fn is_flipped(&self) -> Bool {
            Bool::YES
        }
    }
);

pub struct SettingsRefs {
    pub header_back_btn_ptr: usize,
    pub prefs_title_ptr: usize,
    pub tab_bar_ptr: usize,
    pub tab_sep_ptr: usize,
    pub tab_btn_ptrs: [usize; 4],
    pub prefs_scroll_ptr: usize,
    pub tab_views: [usize; 4],
    pub launch_switch_ptr: usize,
    pub paste_auto_switch_ptr: usize,
    pub limit_popup_ptr: usize,
    pub theme_popup_ptr: usize,
    pub accordion_switch_ptr: usize,
    pub lan_sync_switch_ptr: usize,
    pub lan_status_pill_ptr: usize,
    pub device_name_field_ptr: usize,
    pub pair_code_lbl_ptr: usize,
    pub join_code_field_ptr: usize,
    pub peers_stack_ptr: usize,
    pub storage_summary_lbl_ptr: usize,
    pub keychain_switch_ptr: usize,
    pub access_status_lbl_ptr: usize,
    pub access_open_btn_ptr: usize,
    pub clear_all_btn_ptr: usize,
    pub shortcut_btn_ptr: usize,
    pub excluded_app_field_ptr: usize,
    pub excluded_apps_stack_ptr: usize,
}

impl SettingsRefs {
    pub const fn empty() -> Self {
        Self {
            header_back_btn_ptr: 0,
            prefs_title_ptr: 0,
            tab_bar_ptr: 0,
            tab_sep_ptr: 0,
            tab_btn_ptrs: [0; 4],
            prefs_scroll_ptr: 0,
            tab_views: [0; 4],
            launch_switch_ptr: 0,
            paste_auto_switch_ptr: 0,
            limit_popup_ptr: 0,
            theme_popup_ptr: 0,
            accordion_switch_ptr: 0,
            lan_sync_switch_ptr: 0,
            lan_status_pill_ptr: 0,
            device_name_field_ptr: 0,
            pair_code_lbl_ptr: 0,
            join_code_field_ptr: 0,
            peers_stack_ptr: 0,
            storage_summary_lbl_ptr: 0,
            keychain_switch_ptr: 0,
            access_status_lbl_ptr: 0,
            access_open_btn_ptr: 0,
            clear_all_btn_ptr: 0,
            shortcut_btn_ptr: 0,
            excluded_app_field_ptr: 0,
            excluded_apps_stack_ptr: 0,
        }
    }

    pub fn teardown(&mut self) {
        for ptr in [
            self.header_back_btn_ptr,
            self.prefs_title_ptr,
            self.tab_bar_ptr,
            self.tab_sep_ptr,
            self.prefs_scroll_ptr,
        ] {
            if ptr != 0 {
                unsafe {
                    let v = &*(ptr as *const NSView);
                    v.removeFromSuperview();
                }
            }
        }
        let all_ptrs = [
            self.header_back_btn_ptr,
            self.prefs_title_ptr,
            self.tab_bar_ptr,
            self.tab_sep_ptr,
            self.tab_btn_ptrs[0],
            self.tab_btn_ptrs[1],
            self.tab_btn_ptrs[2],
            self.tab_btn_ptrs[3],
            self.prefs_scroll_ptr,
            self.tab_views[0],
            self.tab_views[1],
            self.tab_views[2],
            self.tab_views[3],
            self.launch_switch_ptr,
            self.paste_auto_switch_ptr,
            self.limit_popup_ptr,
            self.theme_popup_ptr,
            self.accordion_switch_ptr,
            self.lan_sync_switch_ptr,
            self.lan_status_pill_ptr,
            self.device_name_field_ptr,
            self.pair_code_lbl_ptr,
            self.join_code_field_ptr,
            self.peers_stack_ptr,
            self.storage_summary_lbl_ptr,
            self.access_status_lbl_ptr,
            self.access_open_btn_ptr,
            self.clear_all_btn_ptr,
            self.shortcut_btn_ptr,
            self.excluded_app_field_ptr,
            self.excluded_apps_stack_ptr,
        ];
        for ptr in all_ptrs {
            if ptr != 0 {
                let _ = unsafe { Retained::from_raw(ptr as *mut AnyObject) };
            }
        }
        *self = Self::empty();
    }
}

pub fn build_settings_ui(
    mtm: MainThreadMarker,
    content_view: &NSView,
    controller: &BlipAppKitController,
    _panel_w: f64,
    panel_h: f64,
    header_h: f64,
    hotkey_display: &str,
) -> SettingsRefs {
    let ter_col = unsafe { NSColor::tertiaryLabelColor() };
    let sec_col = unsafe { NSColor::secondaryLabelColor() };
    let lbl_col = unsafe { NSColor::labelColor() };

    // 1. Top Header: "←" Back button + "Blip Preferences" title.
    let back_btn = unsafe {
        NSButton::initWithFrame(
            mtm.alloc::<NSButton>(),
            NSRect::new(NSPoint::new(10.0, panel_h - 32.0), NSSize::new(22.0, 22.0)),
        )
    };
    unsafe {
        back_btn.setBordered(false);
        if let Some(img) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            ns_string!("chevron.left"),
            None,
        ) {
            img.setTemplate(true);
            back_btn.setImage(Some(&img));
        } else {
            back_btn.setTitle(ns_string!("←"));
        }
        back_btn.setToolTip(Some(ns_string!("Back to Clipboard (Esc)")));
        back_btn.setTarget(Some(controller));
        back_btn.setAction(Some(sel!(togglePreferencesClicked:)));
        back_btn.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMinYMargin);
        back_btn.setHidden(true);
        content_view.addSubview(&back_btn);
    }

    let prefs_title = unsafe {
        NSTextField::initWithFrame(
            mtm.alloc::<NSTextField>(),
            NSRect::new(NSPoint::new(36.0, panel_h - 31.0), NSSize::new(180.0, 20.0)),
        )
    };
    unsafe {
        prefs_title.setBezeled(false);
        prefs_title.setDrawsBackground(false);
        prefs_title.setEditable(false);
        prefs_title.setSelectable(false);
        prefs_title.setStringValue(ns_string!("Blip Preferences"));
        prefs_title.setFont(Some(&NSFont::boldSystemFontOfSize(14.0)));
        prefs_title.setTextColor(Some(&lbl_col));
        prefs_title.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewMinYMargin);
        prefs_title.setHidden(true);
        content_view.addSubview(&prefs_title);
    }

    // 2. Maccy-style 4-Tab Icon+Label Bar (responsive FillEqually NSStackView).
    let tab_bar_h = 52.0;
    let tab_bar = make_hstack(mtm, 4.0);
    unsafe {
        // NSStackViewDistributionFillEqually = 1
        let _: () = msg_send![&tab_bar, setDistribution: 1_isize];
        tab_bar.setHidden(true);
        // Segmented track: soft rounded well that holds the tab pills.
        tab_bar.setEdgeInsets(objc2_foundation::NSEdgeInsets {
            top: 3.0,
            left: 3.0,
            bottom: 3.0,
            right: 3.0,
        });
        tab_bar.setWantsLayer(true);
        let track: Option<Retained<AnyObject>> = msg_send_id![&tab_bar, layer];
        if let Some(l) = track {
            let bg = NSColor::colorWithCalibratedWhite_alpha(1.0, 0.07);
            let cg: *const c_void = msg_send![&bg, CGColor];
            let _: () = msg_send![&l, setBackgroundColor: cg];
            let _: () = msg_send![&l, setCornerRadius: 10.0_f64];
        }
        content_view.addSubview(&tab_bar);
        let tb_v: &NSView = &tab_bar;
        let c_top = tb_v
            .topAnchor()
            .constraintEqualToAnchor_constant(&content_view.topAnchor(), header_h + 2.0);
        let c_lead = tb_v
            .leadingAnchor()
            .constraintEqualToAnchor_constant(&content_view.leadingAnchor(), 8.0);
        let c_trail = content_view
            .trailingAnchor()
            .constraintEqualToAnchor_constant(&tb_v.trailingAnchor(), 8.0);
        let c_h = tb_v.heightAnchor().constraintEqualToConstant(tab_bar_h);
        NSLayoutConstraint::activateConstraints(&NSArray::from_slice(&[
            &*c_top, &*c_lead, &*c_trail, &*c_h,
        ]));
    }

    let tab_specs = [
        ("General", "gearshape"),
        ("Appearance", "slider.horizontal.3"),
        ("LAN Sync", "wifi"),
        ("Storage", "internaldrive"),
    ];
    let mut tab_btn_ptrs = [0_usize; 4];
    for (idx, (label, symbol)) in tab_specs.iter().enumerate() {
        let btn = unsafe { NSButton::initWithFrame(mtm.alloc::<NSButton>(), NSRect::ZERO) };
        unsafe {
            btn.setTranslatesAutoresizingMaskIntoConstraints(false);
            btn.setBordered(false);
            btn.setWantsLayer(true);
            btn.setTitle(ns_string!(""));
            btn.setTag(idx as isize);
            btn.setTarget(Some(controller));
            btn.setAction(Some(sel!(settingsTabButtonClicked:)));
            let b_v: &NSView = &btn;
            let b_h = b_v
                .heightAnchor()
                .constraintEqualToConstant(tab_bar_h - 6.0);
            b_h.setActive(true);

            // Icon + caption are laid out as one centred vertical group so the
            // spacing between them is fixed regardless of the pill height.
            let icon_view: Retained<NSImageView> =
                msg_send_id![mtm.alloc::<NSImageView>(), initWithFrame: NSRect::ZERO];
            icon_view.setTranslatesAutoresizingMaskIntoConstraints(false);
            if let Some(img) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str(symbol),
                None,
            ) {
                img.setTemplate(true);
                icon_view.setImage(Some(&img));
            }
            // NSImageScaleProportionallyUpOrDown = 3
            let _: () = msg_send![&icon_view, setImageScaling: 3_usize];
            let iv: &NSView = &icon_view;
            let w = iv.widthAnchor().constraintEqualToConstant(22.0);
            let h = iv.heightAnchor().constraintEqualToConstant(22.0);
            NSLayoutConstraint::activateConstraints(&NSArray::from_slice(&[&*w, &*h]));

            let caption = make_label_ctrl(mtm, label, 11.0, &NSColor::secondaryLabelColor());
            let group = make_vstack(mtm, 3.0);
            group.setAlignment(NSLayoutAttribute::CenterX);
            group.addArrangedSubview(&icon_view);
            group.addArrangedSubview(&caption);
            btn.addSubview(&group);
            let g_v: &NSView = &group;
            let cx = g_v
                .centerXAnchor()
                .constraintEqualToAnchor(&b_v.centerXAnchor());
            let cy = g_v
                .centerYAnchor()
                .constraintEqualToAnchor(&b_v.centerYAnchor());
            NSLayoutConstraint::activateConstraints(&NSArray::from_slice(&[&*cx, &*cy]));

            tab_bar.addArrangedSubview(&btn);
        }
        tab_btn_ptrs[idx] = Retained::into_raw(btn) as usize;
    }

    let tab_sep = unsafe {
        NSBox::initWithFrame(
            mtm.alloc::<NSBox>(),
            NSRect::new(NSPoint::ZERO, NSSize::new(200.0, 1.0)),
        )
    };
    unsafe {
        tab_sep.setBoxType(NSBoxType::NSBoxSeparator);
        tab_sep.setTranslatesAutoresizingMaskIntoConstraints(false);
        tab_sep.setHidden(true);
        content_view.addSubview(&tab_sep);
        let ts_v: &NSView = &tab_sep;
        let tb_v: &NSView = &tab_bar;
        let c_top = ts_v
            .topAnchor()
            .constraintEqualToAnchor_constant(&tb_v.bottomAnchor(), 2.0);
        let c_lead = ts_v
            .leadingAnchor()
            .constraintEqualToAnchor(&content_view.leadingAnchor());
        let c_trail = ts_v
            .trailingAnchor()
            .constraintEqualToAnchor(&content_view.trailingAnchor());
        let c_h = ts_v.heightAnchor().constraintEqualToConstant(1.0);
        NSLayoutConstraint::activateConstraints(&NSArray::from_slice(&[
            &*c_top, &*c_lead, &*c_trail, &*c_h,
        ]));
    }

    // 3. Borderless transparent NSScrollView pinned below tab_sep with FlippedDocView.
    let prefs_scroll =
        unsafe { NSScrollView::initWithFrame(mtm.alloc::<NSScrollView>(), NSRect::ZERO) };
    unsafe {
        prefs_scroll.setTranslatesAutoresizingMaskIntoConstraints(false);
        prefs_scroll.setDrawsBackground(false);
        prefs_scroll.setHasVerticalScroller(true);
        prefs_scroll.setAutohidesScrollers(true);
        prefs_scroll.setHidden(true);
        content_view.addSubview(&prefs_scroll);
        let ps_v: &NSView = &prefs_scroll;
        let ts_v: &NSView = &tab_sep;
        let c_top = ps_v
            .topAnchor()
            .constraintEqualToAnchor_constant(&ts_v.bottomAnchor(), 2.0);
        let c_lead = ps_v
            .leadingAnchor()
            .constraintEqualToAnchor(&content_view.leadingAnchor());
        let c_trail = ps_v
            .trailingAnchor()
            .constraintEqualToAnchor(&content_view.trailingAnchor());
        let c_bot = ps_v
            .bottomAnchor()
            .constraintEqualToAnchor_constant(&content_view.bottomAnchor(), -4.0);
        NSLayoutConstraint::activateConstraints(&NSArray::from_slice(&[
            &*c_top, &*c_lead, &*c_trail, &*c_bot,
        ]));
    }

    let flipped_doc: Retained<FlippedDocView> =
        unsafe { msg_send_id![mtm.alloc::<FlippedDocView>(), initWithFrame: NSRect::ZERO] };
    unsafe {
        let fv: &NSView = &flipped_doc;
        fv.setTranslatesAutoresizingMaskIntoConstraints(false);
    }

    let doc_stack = make_vstack(mtm, 10.0);
    unsafe {
        doc_stack.setEdgeInsets(objc2_foundation::NSEdgeInsets {
            top: 12.0,
            left: 0.0,
            bottom: 14.0,
            right: 0.0,
        });
        flipped_doc.addSubview(&doc_stack);
        pin_edges(&doc_stack, &flipped_doc, 0.0);

        prefs_scroll.setDocumentView(Some(&flipped_doc));
        let clip: Retained<NSView> = msg_send_id![&prefs_scroll, contentView];
        let fv: &NSView = &flipped_doc;
        let c_top = fv.topAnchor().constraintEqualToAnchor(&clip.topAnchor());
        let c_lead = fv
            .leadingAnchor()
            .constraintEqualToAnchor(&clip.leadingAnchor());
        let c_w = fv
            .widthAnchor()
            .constraintEqualToAnchor(&clip.widthAnchor());
        NSLayoutConstraint::activateConstraints(&NSArray::from_slice(&[&*c_top, &*c_lead, &*c_w]));
    }

    // --- TAB 0: GENERAL ---
    let tab_general = make_vstack(mtm, 10.0);
    let gen_card = make_card(mtm);
    let gen_inner = make_vstack(mtm, 10.0);
    unsafe {
        gen_card.addSubview(&gen_inner);
        pin_edges(&gen_inner, &gen_card, 12.0);
    }

    // Click-to-record shortcut pill plus a reset-to-default button.
    let shortcut_pill =
        make_push_button(mtm, hotkey_display, controller, sel!(shortcutPillClicked:));
    let shortcut_reset = make_push_button(mtm, "Reset", controller, sel!(shortcutResetClicked:));
    let shortcut_ctl = make_hstack(mtm, 6.0);
    unsafe {
        shortcut_ctl.addArrangedSubview(&shortcut_pill);
        shortcut_ctl.addArrangedSubview(&shortcut_reset);
    }
    add_setting_row(
        mtm,
        &gen_inner,
        "Global Shortcut",
        "Click, then press ⌘ + a key",
        &shortcut_ctl,
        &lbl_col,
        &sec_col,
    );
    add_separator(mtm, &gen_inner);

    let launch_switch = make_switch(mtm, controller, sel!(toggleLaunchAtLogin:));
    add_setting_row(
        mtm,
        &gen_inner,
        "Launch at Login",
        "Start automatically on sign in",
        &launch_switch,
        &lbl_col,
        &sec_col,
    );
    add_separator(mtm, &gen_inner);

    let paste_auto_switch = make_switch(mtm, controller, sel!(togglePasteAuto:));
    add_setting_row(
        mtm,
        &gen_inner,
        "Auto-Paste on Select",
        "Automatically sends ⌘V after selecting an item. Requires macOS Accessibility permission.",
        &paste_auto_switch,
        &lbl_col,
        &sec_col,
    );
    add_separator(mtm, &gen_inner);

    let limit_popup = make_popup(
        mtm,
        &["100 items", "250 items", "500 items", "1000 items"],
        controller,
        sel!(changeHistoryLimitPopup:),
    );
    add_setting_row(
        mtm,
        &gen_inner,
        "Max History",
        "Auto-prune older unpinned clips",
        &limit_popup,
        &lbl_col,
        &sec_col,
    );
    unsafe {
        tab_general.addArrangedSubview(&gen_card);
        stretch_width(&gen_card, &tab_general);
        doc_stack.addArrangedSubview(&tab_general);
        stretch_width_inset(&tab_general, &doc_stack, TAB_SIDE_MARGIN);
    }

    // --- TAB 1: APPEARANCE ---
    let tab_appearance = make_vstack(mtm, 10.0);
    let app_card = make_card(mtm);
    let app_inner = make_vstack(mtm, 10.0);
    unsafe {
        app_card.addSubview(&app_inner);
        pin_edges(&app_inner, &app_card, 12.0);
    }

    let theme_popup = make_popup(
        mtm,
        &["System Auto", "Dark HUD", "Light Popover"],
        controller,
        sel!(changeGlassTheme:),
    );
    add_setting_row(
        mtm,
        &app_inner,
        "Liquid Glass Theme",
        "Backdrop vibrancy style",
        &theme_popup,
        &lbl_col,
        &sec_col,
    );
    add_separator(mtm, &app_inner);

    let accordion_switch = make_switch(mtm, controller, sel!(toggleHoverAccordion:));
    add_setting_row(
        mtm,
        &app_inner,
        "Hover Accordion",
        "Expand previews on hover",
        &accordion_switch,
        &lbl_col,
        &sec_col,
    );
    add_separator(mtm, &app_inner);

    let reset_size_btn = make_push_button(
        mtm,
        "Reset (340×520)",
        controller,
        sel!(resetPanelSizeClicked:),
    );
    add_setting_row(
        mtm,
        &app_inner,
        "Popover Size",
        "Restore default dimensions",
        &reset_size_btn,
        &lbl_col,
        &sec_col,
    );
    unsafe {
        tab_appearance.addArrangedSubview(&app_card);
        stretch_width(&app_card, &tab_appearance);
        tab_appearance.setHidden(true);
        doc_stack.addArrangedSubview(&tab_appearance);
        stretch_width_inset(&tab_appearance, &doc_stack, TAB_SIDE_MARGIN);
    }

    // --- TAB 2: LAN SYNC ---
    let tab_sync = make_vstack(mtm, 10.0);
    let sync_card = make_card(mtm);
    let sync_inner = make_vstack(mtm, 10.0);
    unsafe {
        sync_card.addSubview(&sync_inner);
        pin_edges(&sync_inner, &sync_card, 12.0);
    }

    let lan_sync_switch = make_switch(mtm, controller, sel!(toggleLanSync:));
    let lan_status_pill = make_label_ctrl(mtm, "Active", 11.0, &sec_col);
    let sync_right = make_hstack(mtm, 8.0);
    unsafe {
        sync_right.addArrangedSubview(&lan_status_pill);
        sync_right.addArrangedSubview(&lan_sync_switch);
    }
    add_setting_row(
        mtm,
        &sync_inner,
        "Enable LAN Sync",
        "Noise_XX encrypted sync",
        &sync_right,
        &lbl_col,
        &sec_col,
    );
    add_separator(mtm, &sync_inner);

    let device_name_field = make_input_field(mtm, "Device Name", 130.0, controller);
    add_setting_row(
        mtm,
        &sync_inner,
        "Device Name",
        "Label on synced clips",
        &device_name_field,
        &lbl_col,
        &sec_col,
    );
    add_separator(mtm, &sync_inner);

    let gen_code_btn = make_push_button(mtm, "Generate", controller, sel!(generatePairPinClicked:));
    let pair_code_lbl = make_label_ctrl(mtm, "—", 12.5, &lbl_col);
    unsafe {
        if let Some(mono) = NSFont::userFixedPitchFontOfSize(12.5) {
            pair_code_lbl.setFont(Some(&mono));
        }
    }
    let gen_right = make_hstack(mtm, 8.0);
    unsafe {
        gen_right.addArrangedSubview(&pair_code_lbl);
        gen_right.addArrangedSubview(&gen_code_btn);
    }
    add_setting_row(
        mtm,
        &sync_inner,
        "Pair Device (/pair)",
        "Generate 6-digit PIN",
        &gen_right,
        &lbl_col,
        &sec_col,
    );
    add_separator(mtm, &sync_inner);

    let join_code_field = make_input_field(mtm, "IP + PIN", 98.0, controller);
    let join_btn = make_push_button(mtm, "Join", controller, sel!(connectPairClicked:));
    let join_right = make_hstack(mtm, 6.0);
    unsafe {
        join_right.addArrangedSubview(&join_code_field);
        join_right.addArrangedSubview(&join_btn);
    }
    add_setting_row(
        mtm,
        &sync_inner,
        "Join Peer",
        "e.g. 192.168.1.5 123456",
        &join_right,
        &lbl_col,
        &sec_col,
    );

    let peers_card = make_card(mtm);
    let peers_stack = make_vstack(mtm, 8.0);
    unsafe {
        peers_card.addSubview(&peers_stack);
        pin_edges(&peers_stack, &peers_card, 12.0);
        let hdr = make_label_ctrl(mtm, "PAIRED PEERS", 10.5, &ter_col);
        hdr.setFont(Some(&NSFont::boldSystemFontOfSize(10.5)));
        peers_stack.addArrangedSubview(&hdr);
        tab_sync.addArrangedSubview(&sync_card);
        stretch_width(&sync_card, &tab_sync);
        tab_sync.addArrangedSubview(&peers_card);
        stretch_width(&peers_card, &tab_sync);
        tab_sync.setHidden(true);
        doc_stack.addArrangedSubview(&tab_sync);
        stretch_width_inset(&tab_sync, &doc_stack, TAB_SIDE_MARGIN);
    }

    // --- TAB 3: STORAGE ---
    let tab_storage = make_vstack(mtm, 10.0);
    let stor_card = make_card(mtm);
    let stor_inner = make_vstack(mtm, 10.0);
    unsafe {
        stor_card.addSubview(&stor_inner);
        pin_edges(&stor_inner, &stor_card, 12.0);
    }

    let storage_summary_lbl = make_label_ctrl(mtm, "0 items · 0 pinned", 11.5, &lbl_col);
    add_setting_row(
        mtm,
        &stor_inner,
        "Usage",
        "SQLite history & pins",
        &storage_summary_lbl,
        &lbl_col,
        &sec_col,
    );
    add_separator(mtm, &stor_inner);

    let keychain_switch = make_switch(mtm, controller, sel!(toggleUseKeychain:));
    add_setting_row(
        mtm,
        &stor_inner,
        "Store encryption key in macOS Keychain",
        "Stronger protection against apps/AI agents with Full Disk Access. Prompts for Mac password once.",
        &keychain_switch,
        &lbl_col,
        &sec_col,
    );
    add_separator(mtm, &stor_inner);

    let access_status_lbl = make_label_ctrl(mtm, "Granted", 11.5, &sec_col);
    let access_open_btn =
        make_push_button(mtm, "Settings", controller, sel!(openAccessibilityClicked:));
    let access_right = make_hstack(mtm, 8.0);
    unsafe {
        access_right.addArrangedSubview(&access_status_lbl);
        access_right.addArrangedSubview(&access_open_btn);
    }
    let (access_title, access_subtitle) = permission_row_copy(running_macos_is_27_3_or_later());
    add_setting_row(
        mtm,
        &stor_inner,
        access_title,
        access_subtitle,
        &access_right,
        &lbl_col,
        &sec_col,
    );
    add_separator(mtm, &stor_inner);

    let clear_unpinned_btn = make_push_button(
        mtm,
        "Clear Unpinned",
        controller,
        sel!(clearUnpinnedClicked:),
    );
    let clear_all_btn =
        make_push_button(mtm, "Clear All", controller, sel!(clearAllConfirmClicked:));
    let cleanup_right = make_hstack(mtm, 6.0);
    unsafe {
        cleanup_right.addArrangedSubview(&clear_unpinned_btn);
        cleanup_right.addArrangedSubview(&clear_all_btn);
    }
    add_setting_row(
        mtm,
        &stor_inner,
        "Cleanup",
        "Keep pins or wipe all",
        &cleanup_right,
        &lbl_col,
        &sec_col,
    );

    let excluded_card = make_card(mtm);
    let excluded_apps_stack = make_vstack(mtm, 8.0);
    let excluded_app_field = make_input_field(mtm, "App name or bundle ID", 150.0, controller);
    let add_excluded_btn = make_push_button(mtm, "Add", controller, sel!(addExcludedAppClicked:));
    let excluded_input_row = make_hstack(mtm, 6.0);
    unsafe {
        excluded_input_row.addArrangedSubview(&excluded_app_field);
        excluded_input_row.addArrangedSubview(&add_excluded_btn);
        excluded_card.addSubview(&excluded_apps_stack);
        pin_edges(&excluded_apps_stack, &excluded_card, 12.0);
        let hdr = make_label_ctrl(mtm, "EXCLUDED APPS", 10.5, &ter_col);
        hdr.setFont(Some(&NSFont::boldSystemFontOfSize(10.5)));
        excluded_apps_stack.addArrangedSubview(&hdr);
        excluded_apps_stack.addArrangedSubview(&excluded_input_row);
    }

    let footer_card = make_card(mtm);
    let footer_inner = make_hstack(mtm, 10.0);
    let ver_lbl = make_label_ctrl(
        mtm,
        &format!("Blip v{}", env!("CARGO_PKG_VERSION")),
        11.5,
        &ter_col,
    );
    let quit_btn = make_push_button(mtm, "Quit Blip", controller, sel!(quitAppClicked:));
    unsafe {
        footer_card.addSubview(&footer_inner);
        pin_edges(&footer_inner, &footer_card, 10.0);
        footer_inner.addArrangedSubview(&ver_lbl);
        footer_inner.addArrangedSubview(&quit_btn);
        tab_storage.addArrangedSubview(&stor_card);
        stretch_width(&stor_card, &tab_storage);
        tab_storage.addArrangedSubview(&excluded_card);
        stretch_width(&excluded_card, &tab_storage);
        tab_storage.addArrangedSubview(&footer_card);
        stretch_width(&footer_card, &tab_storage);
        tab_storage.setHidden(true);
        doc_stack.addArrangedSubview(&tab_storage);
        stretch_width_inset(&tab_storage, &doc_stack, TAB_SIDE_MARGIN);
    }

    SettingsRefs {
        header_back_btn_ptr: Retained::into_raw(back_btn) as usize,
        prefs_title_ptr: Retained::into_raw(prefs_title) as usize,
        tab_bar_ptr: Retained::into_raw(tab_bar) as usize,
        tab_sep_ptr: Retained::into_raw(tab_sep) as usize,
        tab_btn_ptrs,
        prefs_scroll_ptr: Retained::into_raw(prefs_scroll) as usize,
        tab_views: [
            Retained::into_raw(tab_general) as usize,
            Retained::into_raw(tab_appearance) as usize,
            Retained::into_raw(tab_sync) as usize,
            Retained::into_raw(tab_storage) as usize,
        ],
        launch_switch_ptr: Retained::into_raw(launch_switch) as usize,
        paste_auto_switch_ptr: Retained::into_raw(paste_auto_switch) as usize,
        limit_popup_ptr: Retained::into_raw(limit_popup) as usize,
        theme_popup_ptr: Retained::into_raw(theme_popup) as usize,
        accordion_switch_ptr: Retained::into_raw(accordion_switch) as usize,
        lan_sync_switch_ptr: Retained::into_raw(lan_sync_switch) as usize,
        lan_status_pill_ptr: Retained::into_raw(lan_status_pill) as usize,
        device_name_field_ptr: Retained::into_raw(device_name_field) as usize,
        pair_code_lbl_ptr: Retained::into_raw(pair_code_lbl) as usize,
        join_code_field_ptr: Retained::into_raw(join_code_field) as usize,
        peers_stack_ptr: Retained::into_raw(peers_stack) as usize,
        storage_summary_lbl_ptr: Retained::into_raw(storage_summary_lbl) as usize,
        keychain_switch_ptr: Retained::into_raw(keychain_switch) as usize,
        access_status_lbl_ptr: Retained::into_raw(access_status_lbl) as usize,
        access_open_btn_ptr: Retained::into_raw(access_open_btn) as usize,
        clear_all_btn_ptr: Retained::into_raw(clear_all_btn) as usize,
        shortcut_btn_ptr: Retained::into_raw(shortcut_pill) as usize,
        excluded_app_field_ptr: Retained::into_raw(excluded_app_field) as usize,
        excluded_apps_stack_ptr: Retained::into_raw(excluded_apps_stack) as usize,
    }
}

pub fn make_vstack(mtm: MainThreadMarker, spacing: f64) -> Retained<NSStackView> {
    let stack = unsafe { NSStackView::new(mtm) };
    unsafe {
        stack.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
        stack.setAlignment(NSLayoutAttribute::Leading);
        stack.setSpacing(spacing);
        stack.setTranslatesAutoresizingMaskIntoConstraints(false);
    }
    stack
}

pub fn make_hstack(mtm: MainThreadMarker, spacing: f64) -> Retained<NSStackView> {
    let stack = unsafe { NSStackView::new(mtm) };
    unsafe {
        stack.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
        stack.setAlignment(NSLayoutAttribute::CenterY);
        stack.setSpacing(spacing);
        stack.setTranslatesAutoresizingMaskIntoConstraints(false);
    }
    stack
}

fn make_card(mtm: MainThreadMarker) -> Retained<NSView> {
    let view = unsafe { NSView::initWithFrame(mtm.alloc::<NSView>(), NSRect::ZERO) };
    unsafe {
        view.setTranslatesAutoresizingMaskIntoConstraints(false);
        view.setWantsLayer(true);
        let bg = NSColor::colorWithCalibratedWhite_alpha(1.0, 0.05);
        let layer: Option<Retained<AnyObject>> = msg_send_id![&view, layer];
        if let Some(l) = layer {
            let cg: *const c_void = msg_send![&bg, CGColor];
            let _: () = msg_send![&l, setBackgroundColor: cg];
            let _: () = msg_send![&l, setCornerRadius: 8.0_f64];
        }
    }
    view
}

fn pin_edges(inner: &NSView, outer: &NSView, pad: f64) {
    unsafe {
        let c1 = inner
            .topAnchor()
            .constraintEqualToAnchor_constant(&outer.topAnchor(), pad);
        let c2 = inner
            .leadingAnchor()
            .constraintEqualToAnchor_constant(&outer.leadingAnchor(), pad);
        let c3 = outer
            .bottomAnchor()
            .constraintEqualToAnchor_constant(&inner.bottomAnchor(), pad);
        let c4 = outer
            .trailingAnchor()
            .constraintEqualToAnchor_constant(&inner.trailingAnchor(), pad);
        NSLayoutConstraint::activateConstraints(&NSArray::from_slice(&[&*c1, &*c2, &*c3, &*c4]));
    }
}

/// Horizontal margin between settings cards and the panel edge.
const TAB_SIDE_MARGIN: f64 = 8.0;

fn stretch_width_inset(child: &NSView, parent: &NSView, margin: f64) {
    unsafe {
        let c1 = child
            .leadingAnchor()
            .constraintEqualToAnchor_constant(&parent.leadingAnchor(), margin);
        let c2 = parent
            .trailingAnchor()
            .constraintEqualToAnchor_constant(&child.trailingAnchor(), margin);
        NSLayoutConstraint::activateConstraints(&NSArray::from_slice(&[&*c1, &*c2]));
    }
}

fn stretch_width(child: &NSView, parent: &NSView) {
    unsafe {
        let c1 = child
            .leadingAnchor()
            .constraintEqualToAnchor(&parent.leadingAnchor());
        let c2 = child
            .trailingAnchor()
            .constraintEqualToAnchor(&parent.trailingAnchor());
        NSLayoutConstraint::activateConstraints(&NSArray::from_slice(&[&*c1, &*c2]));
    }
}

fn add_separator(mtm: MainThreadMarker, parent: &NSStackView) {
    let sep = unsafe { NSBox::initWithFrame(mtm.alloc::<NSBox>(), NSRect::ZERO) };
    unsafe {
        sep.setBoxType(NSBoxType::NSBoxSeparator);
        sep.setTranslatesAutoresizingMaskIntoConstraints(false);
        parent.addArrangedSubview(&sep);
        stretch_width(&sep, parent);
    }
}

fn add_setting_row(
    mtm: MainThreadMarker,
    parent: &NSStackView,
    title: &str,
    desc: &str,
    control: &NSView,
    title_col: &NSColor,
    desc_col: &NSColor,
) {
    let row = make_hstack(mtm, 12.0);
    let left = make_vstack(mtm, 2.0);
    let t_lbl = make_label_ctrl(mtm, title, 12.5, title_col);
    let d_lbl = make_label_ctrl(mtm, desc, 10.5, desc_col);
    unsafe {
        t_lbl.setFont(Some(&NSFont::boldSystemFontOfSize(12.5)));
        if let Some(cell) = t_lbl.cell() {
            cell.setWraps(true);
            cell.setUsesSingleLineMode(false);
        }
        t_lbl.setMaximumNumberOfLines(0);
        t_lbl.setContentCompressionResistancePriority_forOrientation(
            250.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        t_lbl.setContentHuggingPriority_forOrientation(
            250.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        if let Some(cell) = d_lbl.cell() {
            cell.setWraps(true);
            cell.setUsesSingleLineMode(false);
        }
        d_lbl.setMaximumNumberOfLines(0);
        d_lbl.setContentCompressionResistancePriority_forOrientation(
            250.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        d_lbl.setContentHuggingPriority_forOrientation(
            250.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        left.addArrangedSubview(&t_lbl);
        left.addArrangedSubview(&d_lbl);
        let left_v: &NSView = &left;
        left_v.setContentCompressionResistancePriority_forOrientation(
            250.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        left_v.setContentHuggingPriority_forOrientation(
            250.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        control.setContentHuggingPriority_forOrientation(
            750.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        control.setContentCompressionResistancePriority_forOrientation(
            1000.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        row.addArrangedSubview(&left);
        row.addArrangedSubview(control);
        parent.addArrangedSubview(&row);
        stretch_width(&row, parent);
    }
}

pub fn make_label_ctrl(
    mtm: MainThreadMarker,
    text: &str,
    size: f64,
    color: &NSColor,
) -> Retained<NSTextField> {
    let label = unsafe { NSTextField::initWithFrame(mtm.alloc::<NSTextField>(), NSRect::ZERO) };
    unsafe {
        label.setBezeled(false);
        label.setDrawsBackground(false);
        label.setEditable(false);
        label.setSelectable(false);
        label.setStringValue(&NSString::from_str(text));
        label.setFont(Some(&NSFont::systemFontOfSize(size)));
        label.setTextColor(Some(color));
        label.setTranslatesAutoresizingMaskIntoConstraints(false);
    }
    label
}

fn make_switch(
    mtm: MainThreadMarker,
    target: &BlipAppKitController,
    action: Sel,
) -> Retained<NSSwitch> {
    let sw = unsafe { NSSwitch::initWithFrame(mtm.alloc::<NSSwitch>(), NSRect::ZERO) };
    unsafe {
        sw.setTranslatesAutoresizingMaskIntoConstraints(false);
        sw.setTarget(Some(target));
        sw.setAction(Some(action));
    }
    sw
}

fn make_popup(
    mtm: MainThreadMarker,
    items: &[&str],
    target: &BlipAppKitController,
    action: Sel,
) -> Retained<NSPopUpButton> {
    let pop = unsafe {
        NSPopUpButton::initWithFrame_pullsDown(mtm.alloc::<NSPopUpButton>(), NSRect::ZERO, false)
    };
    unsafe {
        pop.setTranslatesAutoresizingMaskIntoConstraints(false);
        for item in items {
            pop.addItemWithTitle(&NSString::from_str(item));
        }
        pop.setTarget(Some(target));
        pop.setAction(Some(action));
    }
    pop
}

pub fn make_push_button(
    mtm: MainThreadMarker,
    title: &str,
    target: &BlipAppKitController,
    action: Sel,
) -> Retained<NSButton> {
    let btn = unsafe { NSButton::initWithFrame(mtm.alloc::<NSButton>(), NSRect::ZERO) };
    unsafe {
        btn.setTranslatesAutoresizingMaskIntoConstraints(false);
        btn.setTitle(&NSString::from_str(title));
        btn.setFont(Some(&NSFont::systemFontOfSize(11.5)));
        btn.setTarget(Some(target));
        btn.setAction(Some(action));
    }
    btn
}

fn make_input_field(
    mtm: MainThreadMarker,
    placeholder: &str,
    width: f64,
    delegate: &BlipAppKitController,
) -> Retained<NSTextField> {
    let tf = unsafe { NSTextField::initWithFrame(mtm.alloc::<NSTextField>(), NSRect::ZERO) };
    unsafe {
        tf.setTranslatesAutoresizingMaskIntoConstraints(false);
        tf.setPlaceholderString(Some(&NSString::from_str(placeholder)));
        tf.setFont(Some(&NSFont::systemFontOfSize(11.5)));
        let tf_v: &NSView = &tf;
        let w = tf_v.widthAnchor().constraintEqualToConstant(width);
        w.setActive(true);
        let del_obj: &AnyObject = delegate;
        let _: () = msg_send![&tf, setDelegate: del_obj];
    }
    tf
}

pub fn set_tab_bar_selection(tab_btn_ptrs: &[usize; 4], active: usize) {
    for (idx, &ptr) in tab_btn_ptrs.iter().enumerate() {
        if ptr == 0 {
            continue;
        }
        let btn = unsafe { &*(ptr as *const NSButton) };
        unsafe {
            let selected = idx == active;
            let layer: Option<Retained<AnyObject>> = msg_send_id![btn, layer];
            if let Some(l) = layer {
                let alpha = if selected { 0.18 } else { 0.0 };
                let bg = NSColor::colorWithCalibratedWhite_alpha(1.0, alpha);
                let cg: *const c_void = msg_send![&bg, CGColor];
                let _: () = msg_send![&l, setBackgroundColor: cg];
                let _: () = msg_send![&l, setBorderWidth: 0.0_f64];
                let _: () = msg_send![&l, setCornerRadius: 7.0_f64];
            }
            let tint = if selected {
                NSColor::labelColor()
            } else {
                NSColor::secondaryLabelColor()
            };
            tint_tree(btn, &tint);
        }
    }
}

/// Applies `tint` to every icon (`setContentTintColor:`) and caption (`setTextColor:`)
/// below `view`.
fn tint_tree(view: &NSView, tint: &NSColor) {
    unsafe {
        for sub in view.subviews().iter() {
            let is_icon: bool = msg_send![sub, isKindOfClass: NSImageView::class()];
            if is_icon {
                let _: () = msg_send![sub, setContentTintColor: tint];
            }
            let is_text: bool = msg_send![sub, isKindOfClass: NSTextField::class()];
            if is_text {
                let _: () = msg_send![sub, setTextColor: tint];
            }
            tint_tree(sub, tint);
        }
    }
}

fn is_macos_27_3_or_later(major: isize, minor: isize, _patch: isize) -> bool {
    (major, minor) >= (27, 3)
}

fn running_macos_is_27_3_or_later() -> bool {
    let v = NSProcessInfo::processInfo().operatingSystemVersion();
    is_macos_27_3_or_later(v.majorVersion, v.minorVersion, v.patchVersion)
}

fn permission_row_copy(is_27_3_plus: bool) -> (&'static str, &'static str) {
    if is_27_3_plus {
        (
            "System & App Protection Override",
            "Click + to add /Applications/Blip.app for Cmd+V auto-paste",
        )
    } else {
        ("Accessibility", "For Cmd+V auto-paste")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_version_threshold_matches_27_3() {
        assert!(!is_macos_27_3_or_later(15, 7, 0));
        assert!(!is_macos_27_3_or_later(27, 2, 9));
        assert!(is_macos_27_3_or_later(27, 3, 0));
        assert!(is_macos_27_3_or_later(27, 3, 1));
    }

    #[test]
    fn permission_row_copy_matches_running_macos_version() {
        let (title_27, desc_27) = permission_row_copy(true);
        assert_eq!(title_27, "System & App Protection Override");
        assert!(desc_27.contains("Click +"));
        assert!(desc_27.contains("/Applications/Blip.app"));

        let (title_old, desc_old) = permission_row_copy(false);
        assert_eq!(title_old, "Accessibility");
        assert!(!desc_old.contains("System & App Protection Override"));
    }
}
