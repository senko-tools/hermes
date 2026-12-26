//! Making the shell: loading what was saved and starting what runs beside it.

use super::*;

impl Shell {
    pub fn new(boot: Boot, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let Boot {
            core,
            events,
            runtime,
            endpoint,
            link,
            warning,
            tray,
            launched,
            link_ready,
            start_hidden,
        } = boot;
        let config = core.config();
        // Which share codecs the GPU decodes (told to voice servers on joining) and what a share
        // can send: looked up once, off the window's thread.
        {
            let core = core.clone();
            let _ = std::thread::Builder::new()
                .name("hermes-codecs".into())
                .spawn(move || {
                    core.set_video_decoders(crate::screen::video_decoders());
                    let caps = crate::screen::share_caps();
                    tracing::info!(
                        "screen share: decodes {:?} besides H.264; sends a low layer: {}, \
                         encodes {:?} besides H.264",
                        crate::screen::video_decoders(),
                        caps.low_layer,
                        caps.encodes
                    );
                });
        }
        let (keybinds, key_warnings) = Keybinds::from_config(&config.keys);
        let collapsed = core
            .paths()
            .map(|p| Collapsed::load(&p.dir))
            .unwrap_or_default();
        let shell = cx.entity().downgrade();
        let subscriptions = vec![
            cx.observe_window_activation(window, |this, window, cx| {
                this.window_activation(window.is_window_active(), cx);
            }),
            cx.observe_window_appearance(window, |this, window, cx| {
                this.system_appearance(window.appearance(), cx);
            }),
            cx.intercept_keystrokes(move |event, window, cx| {
                let _ = shell.update(cx, |this, cx| this.on_key(event, window, cx));
            }),
        ];
        let mut this = Self {
            core,
            runtime,
            window: window.window_handle(),
            config,
            page: Page::Friends,
            selected: Selected::Home,
            recent_channels: HashMap::new(),
            collapsed,
            category_opened: HashMap::new(),
            chats: HashMap::new(),
            images: Images::default(),
            status: None,
            status_serial: 0,
            right_pressed: None,
            hovered_file: None,
            hovered: HashSet::new(),
            hover_tracked: Default::default(),
            rendering: Default::default(),
            surface: std::rc::Rc::new(std::cell::Cell::new(window.window_handle().window_id())),
            outgoing: Default::default(),
            segment_spans: Default::default(),
            control_focus: Default::default(),
            focus_shown: None,
            focus_holder: None,
            copied: None,
            code_blocks: Default::default(),
            closing_serials: HashMap::new(),
            closing_serial: 0,
            reactions_seen: Default::default(),
            scramble_drawn: Default::default(),
            slow_mode_drawn: Default::default(),
            stand_in_frozen_at: Default::default(),
            reconnect_banner: Default::default(),
            notice_height: Default::default(),
            sidebar_order: Default::default(),
            drag_rows: Default::default(),
            drop_at: Default::default(),
            voice_panel_height: Default::default(),
            shown_page: None,
            leaving: None,
            page_serial: 0,
            footer_kind: None,
            footer_seen: 0,
            footer_serial: 0,
            footer_leaving: None,
            selection: Default::default(),
            menu: None,
            dismissed_by_press: None,
            menu_at: Point::default(),
            menu_from: crate::modal::PopupFrom::point(Point::default()),
            popup_triggers: Default::default(),
            popup_bars: Default::default(),
            pointer_over_text: false,
            profile: None,
            profile_cache: HashMap::new(),
            confirm: None,
            confirm_revoke: None,
            recovery: None,
            links_set_aside: HashSet::new(),
            add_instance: None,
            form: None,
            settings: None,
            settings_tab: crate::settings::Tab::default(),
            ui_scale_draft: None,
            themes: Vec::new(),
            theme_previews: Vec::new(),
            space_pages: HashMap::new(),
            open_space_page: None,
            results: HashMap::new(),
            previous_page: None,
            command_bar: None,
            emoji_picker: None,
            keybinds,
            friends_tab: crate::friends::FriendsTab::default(),
            show_members: true,
            sidebar_visible: true,
            resizing: None,
            resizing_members: false,
            resizing_thread: false,
            thread: None,
            closed_thread: None,
            thread_has_box: false,
            hover_scope: Default::default(),
            auto_idle: false,
            last_spoke: std::time::Instant::now(),
            last_message_sound: None,
            system_reduce_motion: false,
            update: None,
            update_dismissed: false,
            update_notes_open: false,
            update_check: UpdateCheck::Idle,
            time_codes_open: false,
            form_serial: 0,
            space_info: None,
            newer_server_dismissed: false,
            crash_report: None,
            updater: None,
            new_dm: None,
            system_dark: crate::settings::is_dark(window.appearance()),
            forward: None,
            downloads: Vec::new(),
            reactors: Default::default(),
            viewer: None,
            keys_dialog: None,
            unencrypted_popup: None,
            sign_out: None,
            accounts_card: None,
            rail_scroll: gpui_kit::ScrollHandle::new(),
            rail_pill_slot: std::cell::Cell::new(0.),
            row_tints: Default::default(),
            grow_heights: Default::default(),
            syntax_cache: Default::default(),
            markup_cache: Default::default(),
            link_cards: HashMap::new(),
            member_groups_cache: Default::default(),
            member_list: Default::default(),
            smooth_scroll: crate::smooth_scroll::SmoothScroll::default(),
            redraw_at: Default::default(),
            crop: None,
            media: Default::default(),
            utc_offset: hermes_client_core::time::local_offset_secs(),
            next_upload: 0,
            voice_message: None,
            joining: None,
            leaving_voice: false,
            join_after_leave: None,
            headphones_hint_shown: false,
            input_level: -60.0,
            input_open: false,
            device_marks_hidden: [false, false],
            diagnostics: None,
            meter_open: false,
            meter_shown: -60.0,
            meter_drawn: Instant::now(),
            ptt_down: false,
            ptt_keys: Arc::default(),
            ptt_held: crate::ptt::Held::default(),
            root_focus: cx.focus_handle(),
            call: None,
            volume_menu: None,
            net: NetHistory::default(),
            net_range: crate::voice::NET_RANGES[0],
            net_graph: 0,
            net_hover: None,
            viewport: window.viewport_size(),
            network_open: None,
            room_area: crate::voice::no_area(),
            camera: None,
            camera_dialog: None,
            cameras: HashMap::new(),
            watched_cameras: HashSet::new(),
            reader_on: Default::default(),
            before_menu: None,
            walking: None,
            menu_reading: Default::default(),
            hidden_cameras: HashSet::new(),
            cameras_small: true,
            share_menu: None,
            share_generation: 0,
            screen_list: Vec::new(),
            capture: None,
            picking_share: false,
            share_sound: None,
            screens: HashMap::new(),
            enlarged_share: None,
            watching_shares: HashSet::new(),
            plugins: Default::default(),
            shares_small: false,
            screen_latest: None,
            popped_out: None,
            overlay: Default::default(),
            overlay_place: None,
            call_window: Default::default(),
            call_window_key: None,
            chat_windows: Default::default(),
            chat_windows_reopened: false,
            quitting: false,
            tray,
            global_keys: None,
            launched,
            first_frame: Default::default(),
            frame_rate: Default::default(),
            first_chat: Default::default(),
            gateways_ready: Default::default(),
            first_server: Default::default(),
            window_visible: !start_hidden,
            scale: window.scale_factor(),
            restore: None,
            title: String::new(),
            title_bar: None,
            taskbar_count: None,
            focus_composer: false,
            focused: true,
            _subscriptions: subscriptions,
        };
        this.restore_layout();
        let _ = std::thread::Builder::new()
            .name("clear-pasted".into())
            .spawn(crate::open::clear_pasted);
        this.reload_theme(cx);
        this.system_reduce_motion = cx.reduce_motion();
        this.show_members = this.config.sidebar.show_members;
        this.sidebar_visible = this.config.sidebar.visible;
        this.apply_motion(cx);
        crate::theme::scale_text(window);
        this.start_theme_watcher(cx);
        this.start_idle_watch(cx);
        this.start_plugins(cx);
        this.watch_for_updates(cx);
        this.offer_crash_report(cx);
        if let Some(warning) = key_warnings.into_iter().next() {
            this.warn(warning, cx);
        }
        this.start_event_pump(events, cx);
        this.start_link_listener(endpoint, cx);
        this.start_heartbeat(cx);
        this.start_meter_timer(cx);
        this.start_call_clock(cx);
        this.start_media_sweep(cx);
        this.start_scramble_clock(cx);
        this.start_net_sampler(cx);
        this.start_screen_decoder(cx);
        this.start_desktop(start_hidden, window, cx);
        tracing::info!(
            elapsed_ms = this.launched.elapsed().as_millis(),
            "window opened"
        );
        this.crash_test();
        if let Some(warning) = warning {
            this.show_status(format!("config: {warning}"), Level::Warning, cx);
        }
        if let Some(link) = link {
            this.run(cx, link_ready, move |this, _, window, cx| {
                this.open_link(link, window, cx)
            });
        } else if this.config.instances.is_empty() {
            // The first start: Setup, which can be put off.
            this.open_add_instance(String::new(), window, cx);
        }
        this
    }
}
