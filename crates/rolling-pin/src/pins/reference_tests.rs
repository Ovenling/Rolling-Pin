#![allow(
    clippy::float_cmp,
    reason = "these tests assert exact integral pixel translations and unchanged state"
)]
use super::*;
use rolling_pin_core::{Rect, Size};

fn fixture() -> (PinModel, PinId, Vec<OutputGeometry>) {
    let config = Config::default();
    let outputs = vec![
        OutputGeometry::new("test", Rect::from_xywh(0.0, 0.0, 800.0, 600.0).unwrap()).unwrap(),
    ];
    let source = Arc::new(Image::from_rgba(120, 80, vec![255; 120 * 80 * 4]).unwrap());
    let pin = Pin::new(
        &outputs[0],
        Point::new(100.0, 100.0),
        Size::new(120.0, 80.0),
        120 * 80 * 4,
        rolling_pin_core::PinConstraints::from_config(&config).unwrap(),
    )
    .unwrap();
    let id = pin.id();
    let mut model = PinModel::new(&config).unwrap();
    model.add(pin, source).unwrap();
    (model, id, outputs)
}

#[test]
fn reference_drag_and_nudge_keep_exact_positions_near_monitor_edges() {
    let (mut model, id, outputs) = fixture();
    model.press(id, 10.0, 10.0, BTN_LEFT).unwrap();
    model.release(id, -85.0, 10.0, BTN_LEFT, &outputs).unwrap();
    assert_eq!(model.store.get(id).unwrap().global_origin().x, 5.0);
    model.nudge(id, 1.0, -10.0, &outputs).unwrap();
    assert_eq!(
        model.store.get(id).unwrap().global_origin(),
        Point::new(6.0, 90.0)
    );
}

#[test]
fn reference_crop_preserves_selected_position_and_original_exports() {
    let (mut model, id, outputs) = fixture();
    let original = Arc::clone(&model.payload(id).unwrap().source);
    model
        .activate_control(id, HoverControl::CropView, &outputs)
        .unwrap();
    model.press(id, 30.0, 20.0, BTN_LEFT).unwrap();
    model.release(id, 90.0, 60.0, BTN_LEFT, &outputs).unwrap();
    let pin = model.store.get(id).unwrap();
    assert_eq!(pin.global_origin(), Point::new(130.0, 120.0));
    assert_eq!(pin.presentation_size().unwrap(), Size::new(60.0, 40.0));
    assert_eq!(model.payload(id).unwrap().view.dimensions(), (60, 40));
    model
        .activate_control(id, HoverControl::RotateClockwise, &outputs)
        .unwrap();
    assert_eq!(
        model.store.get(id).unwrap().presentation_size().unwrap(),
        Size::new(40.0, 60.0)
    );
    for action in [HoverControl::Copy, HoverControl::Save] {
        let effects = model.activate_control(id, action, &outputs).unwrap();
        let (ModelEffect::CopyRequested { source, .. } | ModelEffect::SaveRequested { source, .. }) =
            &effects[0]
        else {
            panic!("export missing");
        };
        assert!(Arc::ptr_eq(source, &original));
    }
    model
        .activate_control(id, HoverControl::ResetView, &outputs)
        .unwrap();
    assert_eq!(
        model.store.get(id).unwrap().presentation_size().unwrap(),
        Size::new(120.0, 80.0)
    );
}

#[test]
fn reference_crop_cancels_on_escape_hide_and_tiny_selection() {
    let (mut model, id, outputs) = fixture();
    let before = model.store.get(id).unwrap().presentation_rect().unwrap();
    model
        .activate_control(id, HoverControl::CropView, &outputs)
        .unwrap();
    model.press(id, 30.0, 20.0, BTN_LEFT).unwrap();
    model.release(id, 30.5, 60.0, BTN_LEFT, &outputs).unwrap();
    assert_eq!(
        model.store.get(id).unwrap().presentation_rect().unwrap(),
        before
    );
    model
        .activate_control(id, HoverControl::CropView, &outputs)
        .unwrap();
    model
        .key_event(id, Keysym::Escape, false, false, &outputs)
        .unwrap();
    assert!(model.payload(id).unwrap().crop.is_none());
    model
        .activate_control(id, HoverControl::CropView, &outputs)
        .unwrap();
    model.set_hidden(true);
    assert!(model.payload(id).unwrap().crop.is_none());
}

#[test]
fn reference_arrow_shortcuts_use_shift_for_ten_pixel_steps() {
    let (mut model, id, outputs) = fixture();
    model
        .key_event(id, Keysym::Right, false, false, &outputs)
        .unwrap();
    model
        .key_event(id, Keysym::Down, false, true, &outputs)
        .unwrap();
    assert_eq!(
        model.store.get(id).unwrap().global_origin(),
        Point::new(101.0, 110.0)
    );
}

#[test]
fn size_menu_uses_configured_zoom_steps_and_skips_redraw_at_limits() {
    let (mut model, id, outputs) = fixture();
    let mut config = Config::default();
    config.pin.wheel_factor = 1.25;
    config.pin.minimum_scale = 0.8;
    config.pin.maximum_scale = 1.25;
    model.store = model.replacement_store(&config).unwrap();
    let center = model.store.get(id).unwrap().center().unwrap();
    model
        .activate_control(id, HoverControl::SizeUp, &outputs)
        .unwrap();
    assert_eq!(
        model.store.get(id).unwrap().presentation_size().unwrap(),
        Size::new(150.0, 100.0)
    );
    assert_eq!(model.store.get(id).unwrap().center().unwrap(), center);
    assert!(
        model
            .activate_control(id, HoverControl::SizeUp, &outputs)
            .unwrap()
            .is_empty()
    );
    model
        .activate_control(id, HoverControl::SizeDown, &outputs)
        .unwrap();
    assert_eq!(
        model.store.get(id).unwrap().presentation_rect().unwrap(),
        Rect::from_xywh(100.0, 100.0, 120.0, 80.0).unwrap()
    );
    model
        .activate_control(id, HoverControl::SizeDown, &outputs)
        .unwrap();
    assert_eq!(
        model.store.get(id).unwrap().presentation_size().unwrap(),
        Size::new(96.0, 64.0)
    );
    assert_eq!(model.store.get(id).unwrap().center().unwrap(), center);
    assert!(
        model
            .activate_control(id, HoverControl::SizeDown, &outputs)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn size_menu_and_counterclockwise_preserve_cropped_view_and_source() {
    let (mut model, id, outputs) = fixture();
    let source = Arc::clone(&model.payload(id).unwrap().source);
    model
        .activate_control(id, HoverControl::CropView, &outputs)
        .unwrap();
    model.press(id, 30.0, 20.0, BTN_LEFT).unwrap();
    model.release(id, 90.0, 60.0, BTN_LEFT, &outputs).unwrap();
    model
        .activate_control(id, HoverControl::FlipHorizontal, &outputs)
        .unwrap();
    let original_view = model.payload(id).unwrap().view;
    let center = model.store.get(id).unwrap().center().unwrap();
    model
        .activate_control(id, HoverControl::RotateCounterclockwise, &outputs)
        .unwrap();
    assert_eq!(
        model.store.get(id).unwrap().presentation_size().unwrap(),
        Size::new(40.0, 60.0)
    );
    model
        .activate_control(id, HoverControl::SizeUp, &outputs)
        .unwrap();
    let size = model.store.get(id).unwrap().presentation_size().unwrap();
    assert!((size.width - 44.0).abs() < 1e-9 && (size.height - 66.0).abs() < 1e-9);
    assert_eq!(model.store.get(id).unwrap().center().unwrap(), center);
    model
        .activate_control(id, HoverControl::SizeDown, &outputs)
        .unwrap();
    model
        .activate_control(id, HoverControl::RotateClockwise, &outputs)
        .unwrap();
    assert_eq!(model.payload(id).unwrap().view, original_view);
    assert!(Arc::ptr_eq(&model.payload(id).unwrap().source, &source));
}

#[test]
fn size_menu_shrinking_across_a_monitor_gap_keeps_the_pin_reachable() {
    let config = Config::default();
    let outputs = vec![
        OutputGeometry::new("left", Rect::from_xywh(-300.0, 0.0, 200.0, 300.0).unwrap()).unwrap(),
        OutputGeometry::new("right", Rect::from_xywh(100.0, 0.0, 200.0, 300.0).unwrap()).unwrap(),
    ];
    let source = Arc::new(Image::from_rgba(220, 80, vec![255; 220 * 80 * 4]).unwrap());
    let pin = Pin::new_across_outputs(
        &outputs[0],
        &outputs,
        Point::new(-110.0, 100.0),
        Size::new(220.0, 80.0),
        220 * 80 * 4,
        rolling_pin_core::PinConstraints::from_config(&config).unwrap(),
    )
    .unwrap();
    let id = pin.id();
    let mut model = PinModel::new(&config).unwrap();
    model.add(pin, source).unwrap();
    model
        .activate_control(id, HoverControl::SizeDown, &outputs)
        .unwrap();
    let rect = model.store.get(id).unwrap().presentation_rect().unwrap();
    assert!(
        outputs
            .iter()
            .any(|output| output.logical_rect.intersection(rect).is_some()),
        "shrinking must not strand the entire pin inside a monitor gap"
    );
}

#[test]
fn grouped_menu_hits_actions_and_skips_separator_gaps_at_each_height() {
    let mut menu = PinContextMenu::at(10.0, 20.0, 120.0, 80.0).unwrap();
    for height in [379.0, 300.0, 180.0] {
        menu.height = height;
        for (y, expected) in [
            (16., Some(HoverControl::Copy)),
            (48., Some(HoverControl::Save)),
            (68., None),
            (89., Some(HoverControl::FlipHorizontal)),
            (121., Some(HoverControl::RotateClockwise)),
            (153., Some(HoverControl::RotateCounterclockwise)),
            (185., Some(HoverControl::CropView)),
            (217., Some(HoverControl::ResetView)),
            (237., None),
            (258., Some(HoverControl::Size)),
            (290., Some(HoverControl::Opacity)),
            (310., None),
            (331., Some(HoverControl::ClickThrough)),
            (363., Some(HoverControl::Close)),
        ] {
            assert_eq!(menu.control_at(20., 20. + y * height / 379.), expected);
        }
        assert_eq!(menu.control_at(20.0, 20.0 + height), None);
        assert_eq!(menu.control_at(9.0, 21.0), None);
    }
}

#[test]
fn grouped_menu_separator_click_keeps_the_menu_and_pin_unchanged() {
    let (mut model, id, outputs) = fixture();
    model.wheel(id, 30.0, 30.0, -2.0, false, &outputs).unwrap();
    model.press(id, 0.0, 0.0, BTN_RIGHT).unwrap();
    model.press(id, 10.0, 68.0, BTN_LEFT).unwrap();
    let effects = model.release(id, 10.0, 68.0, BTN_LEFT, &outputs).unwrap();
    assert!(effects.is_empty());
    assert!(model.payload(id).unwrap().context_menu.is_some());
    assert_eq!(model.store.get(id).unwrap().opacity(), 0.8);
}

#[test]
fn grouped_menu_first_row_copies_the_original_payload() {
    let (mut model, id, outputs) = fixture();
    let original = Arc::clone(&model.payload(id).unwrap().source);
    model.press(id, 0.0, 0.0, BTN_RIGHT).unwrap();
    model.press(id, 10.0, 14.0, BTN_LEFT).unwrap();
    let effects = model.release(id, 10.0, 14.0, BTN_LEFT, &outputs).unwrap();
    assert!(effects.iter().any(
        |e| matches!(e, ModelEffect::CopyRequested { source, .. } if Arc::ptr_eq(source, &original))
    ));
    assert!(model.payload(id).unwrap().context_menu.is_none());
}

#[test]
fn reference_menu_keeps_all_actions_on_a_short_output() {
    let (mut model, id, _) = fixture();
    let outputs = vec![
        OutputGeometry::new("test", Rect::from_xywh(0.0, 0.0, 400.0, 300.0).unwrap()).unwrap(),
    ];
    model
        .pointer_event(
            id,
            ModelPointerEvent::Press {
                x: 20.0,
                y: 20.0,
                button: BTN_RIGHT,
            },
            &outputs,
        )
        .unwrap();
    let menu = model.payload(id).unwrap().context_menu.unwrap();
    let geometry =
        menu_surface_geometry(model.store.get(id).unwrap(), menu, &outputs[0], 1).unwrap();
    assert!(geometry.logical_height <= 300);
    assert_eq!(
        menu.control_at(menu.left + 10.0, menu.top + menu.height - 2.0),
        Some(HoverControl::Close)
    );
}

#[test]
fn reference_starting_another_crop_redraws_the_cancelled_selection() {
    let (mut model, id, outputs) = fixture();
    let pin = Pin::new(
        &outputs[0],
        Point::new(400.0, 100.0),
        Size::new(120.0, 80.0),
        120 * 80 * 4,
        model.store.constraints(),
    )
    .unwrap();
    let second = pin.id();
    let source = Arc::clone(&model.payload(id).unwrap().source);
    model.add(pin, source).unwrap();
    model
        .activate_control(id, HoverControl::CropView, &outputs)
        .unwrap();
    let effects = model
        .activate_control(second, HoverControl::CropView, &outputs)
        .unwrap();
    assert!(model.payload(id).unwrap().crop.is_none());
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, ModelEffect::Redraw(pin) if *pin == id))
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, ModelEffect::RefreshInputRegion(pin) if *pin == id))
    );
}

#[test]
fn reference_release_without_crop_press_clears_the_overlay_and_input_mask() {
    let (mut model, id, outputs) = fixture();
    model
        .activate_control(id, HoverControl::CropView, &outputs)
        .unwrap();
    let effects = model.release(id, 10.0, 10.0, BTN_LEFT, &outputs).unwrap();
    assert!(model.payload(id).unwrap().crop.is_none());
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, ModelEffect::Redraw(pin) if *pin == id))
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, ModelEffect::RefreshInputRegion(pin) if *pin == id))
    );
}

#[test]
fn reference_render_and_input_mask_follow_the_same_rotated_crop() {
    let mut rgba = vec![0; 40 * 20 * 4];
    for y in 0..20 {
        for x in 0..20 {
            rgba[(y * 40 + x) * 4..(y * 40 + x) * 4 + 4].copy_from_slice(&[220, 30, 40, 255]);
        }
    }
    let source = Image::from_rgba(40, 20, rgba).unwrap();
    let mut view = ReferenceView::new(40, 20);
    view.rotate_clockwise();
    let geometry = SurfaceGeometry {
        logical_width: 20,
        logical_height: 40,
        buffer_width: 20,
        buffer_height: 40,
        buffer_scale: 1,
        margin_left: 0,
        margin_top: 0,
    };
    let slice = PinSliceGeometry {
        surface: geometry,
        pin_offset_x: 0.0,
        pin_offset_y: 0.0,
        slice_width: 20.0,
        slice_height: 40.0,
        presentation_width: 20.0,
        presentation_height: 40.0,
    };
    let stop = AtomicBool::new(false);
    let pending = AtomicUsize::new(0);
    let cancel = PaintCancellation::new(&stop, &pending);
    let mut buffer = vec![0; 20 * 40 * 4];
    paint_pin_slice_view(
        &mut buffer,
        20,
        40,
        &source,
        1.0,
        view,
        None,
        None,
        slice,
        &cancel,
        None,
    )
    .unwrap();
    assert_eq!(
        &buffer[(10 * 20 + 10) * 4..(10 * 20 + 10) * 4 + 4],
        &argb_bytes(220, 30, 40, 255)
    );
    assert_eq!(
        &buffer[(30 * 20 + 10) * 4..(30 * 20 + 10) * 4 + 4],
        &[0, 0, 0, 0]
    );
    let rects = pin_view_input_rectangles(
        ViewedImage {
            source: &source,
            view,
        },
        geometry,
        false,
        false,
    )
    .unwrap();
    let hit = |x, y| {
        rects
            .iter()
            .any(|r| x >= r.x && x < r.right() && y >= r.y && y < r.bottom())
    };
    assert!(hit(10, 10));
    assert!(!hit(10, 30));
    let view = view.cropped(0, 20, 20, 40).unwrap();
    let rects = pin_view_input_rectangles(
        ViewedImage {
            source: &source,
            view,
        },
        geometry,
        false,
        false,
    )
    .unwrap();
    assert!(
        !rects
            .iter()
            .any(|r| 10 >= r.x && 10 < r.right() && 10 >= r.y && 10 < r.bottom())
    );
}

#[test]
fn menu_keyboard_and_pointer_share_submenu_actions() {
    let (mut model, id, outputs) = fixture();
    model.press(id, 0., 0., BTN_RIGHT).unwrap();
    model.press(id, 10., 290., BTN_LEFT).unwrap();
    model.release(id, 10., 290., BTN_LEFT, &outputs).unwrap();
    let menu = model.payload(id).unwrap().context_menu.unwrap();
    assert_eq!(menu.page, Page::Opacity);
    assert_eq!(menu.control_at(20., 57.), Some(HoverControl::OpacityDown));
    model
        .key_event(id, Keysym::Escape, false, false, &outputs)
        .unwrap();
    assert_eq!(
        model.payload(id).unwrap().context_menu.unwrap().page,
        Page::Main
    );
    model
        .key_event(id, Keysym::Right, false, false, &outputs)
        .unwrap();
    model
        .key_event(id, Keysym::Return, false, false, &outputs)
        .unwrap();
    assert_eq!(model.store.get(id).unwrap().opacity(), 0.9);
    for y in [57., 89.] {
        model.press(id, 20., y, BTN_LEFT).unwrap();
        model.release(id, 20., y, BTN_LEFT, &outputs).unwrap();
        assert_eq!(
            model.payload(id).unwrap().context_menu.unwrap().page,
            Page::Opacity
        );
    }
    assert_eq!(model.store.get(id).unwrap().opacity(), 0.9);
    model.press(id, 20., 121., BTN_LEFT).unwrap();
    model.release(id, 20., 121., BTN_LEFT, &outputs).unwrap();
    assert_eq!(model.store.get(id).unwrap().opacity(), 1.);
    assert!(model.payload(id).unwrap().context_menu.is_none());
}

#[test]
fn size_steps_keep_the_submenu_at_the_same_desktop_point() {
    let (mut model, id, outputs) = fixture();
    model.press(id, 0., 0., BTN_RIGHT).unwrap();
    model.select_menu(id, HoverControl::Size, &outputs).unwrap();
    for y in [89., 89., 57., 57.] {
        let origin = model.store.get(id).unwrap().global_origin();
        let (x, y) = (120. - origin.x, 100. + y - origin.y);
        model.press(id, x, y, BTN_LEFT).unwrap();
        model.release(id, x, y, BTN_LEFT, &outputs).unwrap();
        let menu = model.payload(id).unwrap().context_menu.unwrap();
        let next = model.store.get(id).unwrap().global_origin();
        assert_eq!(menu.page, Page::Size);
        assert_eq!((next.x + menu.left, next.y + menu.top), (100., 100.));
    }
}
