use crate::il2cpp::{ColorRgba, GcHandle, Il2CppApi, Il2CppObject, UnityBounds, UnityRect, Vec3};
use crate::ops::hair_acc::clear_hair_guides;
use crate::ops::state::{
    check_expected_token, ensure_edit_screen, resolve_live_model, wait_until_settled,
};
use anyhow::{anyhow, bail, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use std::ffi::c_void;
use std::path::Path;
use std::ptr;
use std::time::{Duration, Instant};

pub fn list_expressions() -> Result<Value> {
    crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, None)?;
        let face = a.get_obj(m.edit_root, "FaceEditor")?;
        let cats = a.enumerate(a.get_obj(face, "ExpressionParameterCategories")?)?;
        let mut exprs = Vec::new();
        for c in cats {
            let compat = a
                .get_string(c, "SynthesizedCompatKey")?
                .unwrap_or_default();
            let id = compat.rsplit('.').next().unwrap_or(&compat).to_string();
            exprs.push(json!({
                "id": id,
                "label": a.display_label(c, &id),
                "compat_key": compat,
            }));
        }
        Ok(json!({
            "model_token": m.token,
            "count": exprs.len(),
            "expressions": exprs,
        }))
    })
}

pub fn preview_expression(params: &Value) -> Result<Value> {
    let expected = check_expected_token(params).map(|s| s.to_string());
    let expr = params.get("expression").and_then(|v| v.as_str());

    let res = crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        ensure_edit_screen(a, &m)?;
        let face = a.get_obj(m.edit_root, "FaceEditor")?;
        let reset = match expr {
            None => true,
            Some(s) => matches!(
                s.trim().to_ascii_lowercase().as_str(),
                "" | "none" | "reset" | "default"
            ),
        };
        if reset {
            a.invoke(face, "ResetExpression", &[])?;
            return Ok(json!({
                "ok": true,
                "expression": null,
                "reset": true,
                "model_token": m.token,
            }));
        }
        let target_expr = expr.unwrap();
        let cats = a.enumerate(a.get_obj(face, "ExpressionParameterCategories")?)?;
        let found = cats
            .into_iter()
            .find(|&c| {
                let compat = a
                    .get_string(c, "SynthesizedCompatKey")
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                let short = compat.rsplit('.').next().unwrap_or(&compat);
                short.eq_ignore_ascii_case(target_expr)
                    || a.display_label(c, "").eq_ignore_ascii_case(target_expr)
            })
            .ok_or_else(|| anyhow!("UNKNOWN_EXPRESSION: '{target_expr}' (call list_expressions)"))?;

        a.invoke(
            face,
            "set_SelectedExpressionParameterCategory",
            &[found as *mut c_void],
        )?;
        a.invoke(face, "UpdateExpression", &[])?;
        Ok(json!({
            "ok": true,
            "expression": target_expr,
            "model_token": m.token,
        }))
    })?;

    wait_until_settled(2, Duration::from_secs(10))?;
    Ok(res)
}

pub fn control_camera(params: &Value) -> Result<Value> {
    let region = params
        .get("region")
        .and_then(|v| v.as_str())
        .unwrap_or("face");
    let angle = params
        .get("angle")
        .and_then(|v| v.as_str())
        .unwrap_or("front");
    let custom_yaw = params.get("yaw").and_then(|v| v.as_f64()).map(|n| n as f32);
    let zoom_scale = params
        .get("distance_scale")
        .and_then(|v| v.as_f64())
        .unwrap_or(1.0)
        .clamp(0.2, 4.0) as f32;

    let res = crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, None)?;
        let cam_pos = a.get_field_ptr(m.avatar_editor, "editAvatarCameraPosition")?;
        if cam_pos.is_null() {
            bail!("editAvatarCameraPosition is null on AvatarEditor");
        }

        if region.eq_ignore_ascii_case("reset") {
            a.invoke(cam_pos, "ResetPosition", &[])?;
            let init_pos = a.get_field_val::<Vec3>(cam_pos, "_initialPosition")?;
            let init_ctr = a.get_field_val::<Vec3>(cam_pos, "_initialRotationCenter")?;
            let mut p = init_pos;
            let mut c = init_ctr;
            a.invoke(
                cam_pos,
                "SetCustomView",
                &[
                    &mut p as *mut Vec3 as *mut c_void,
                    &mut c as *mut Vec3 as *mut c_void,
                ],
            )?;
            return Ok(json!({ "ok": true, "region": "reset", "model_token": m.token }));
        }

        let (center_frac, view_frac): (f32, f32) = match region.to_ascii_lowercase().as_str() {
            "face" => (0.91, 0.24),
            "head" => (0.90, 0.33),
            "upper" | "bust" => (0.72, 0.58),
            "body" | "full" => (0.50, 0.86),
            "legs" => (0.33, 0.62),
            "feet" | "shoes" => (0.11, 0.28),
            other => bail!(
                "UNKNOWN_CAMERA_REGION '{other}' (expected face, head, upper, body, legs, feet, or reset)"
            ),
        };

        let yaw_deg: f32 = if let Some(y) = custom_yaw {
            y
        } else {
            match angle.to_ascii_lowercase().as_str() {
                "front" => 0.0,
                "3q" | "three_quarter" | "3q_right" | "threequarter_right" => 38.0,
                "3q_left" | "threequarter_left" => -38.0,
                "right" | "side" | "profile" => 90.0,
                "left" => -90.0,
                "back" => 180.0,
                other => bail!(
                    "UNKNOWN_CAMERA_ANGLE '{other}' (expected front, 3q_right, 3q_left, right, left, back)"
                ),
            }
        };

        let c0 = a.get_field_val::<Vec3>(cam_pos, "_initialRotationCenter")?;
        let p0 = a.get_field_val::<Vec3>(cam_pos, "_initialPosition")?;
        let mut dx = p0.x - c0.x;
        let dy = p0.y - c0.y;
        let mut dz = p0.z - c0.z;
        let dist0 = (dx * dx + dy * dy + dz * dz).sqrt().max(0.5);
        let len_xz = (dx * dx + dz * dz).sqrt();
        if len_xz > 1e-5 {
            dx /= len_xz;
            dz /= len_xz;
        } else {
            dx = 0.0;
            dz = 1.0;
        }
        let rad = yaw_deg.to_radians();
        let (cs, sn) = (rad.cos(), rad.sin());
        let rdx = dx * cs + dz * sn;
        let rdz = -dx * sn + dz * cs;

        // Measure live avatar height via FaceSMR bounds top
        let face = a.get_obj(m.edit_root, "FaceEditor")?;
        let face_smr = a.invoke(face, "GetFaceSMR", &[])?;
        let top_y = if !face_smr.is_null() {
            let b_box = a.invoke(face_smr, "get_bounds", &[])?;
            let b = a.unbox::<UnityBounds>(b_box)?;
            (b.center.y + b.extents.y * 1.15).max(0.5)
        } else {
            1.58
        };

        let mut target_ctr = Vec3 {
            x: c0.x,
            y: center_frac * top_y,
            z: c0.z,
        };
        let dist = dist0 * view_frac * zoom_scale;
        let mut target_pos = Vec3 {
            x: target_ctr.x + rdx * dist,
            y: target_ctr.y,
            z: target_ctr.z + rdz * dist,
        };

        a.invoke(
            cam_pos,
            "SetCustomView",
            &[
                &mut target_pos as *mut Vec3 as *mut c_void,
                &mut target_ctr as *mut Vec3 as *mut c_void,
            ],
        )?;

        Ok(json!({
            "ok": true,
            "region": region,
            "angle": angle,
            "yaw_deg": yaw_deg,
            "model_token": m.token,
        }))
    })?;

    wait_until_settled(2, Duration::from_secs(5))?;
    Ok(res)
}

fn render_rt_to_png(
    a: &Il2CppApi,
    rt: *mut Il2CppObject,
    width: i32,
    height: i32,
    flip_y: bool,
) -> Result<Vec<u8>> {
    let rt_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.RenderTexture")?;
    let tex_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.Texture2D")?;
    let uobj_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.Object")?;
    let destroy_m = a.find_method(uobj_cls, "DestroyImmediate", 1)?;

    // Resolve multisampled RenderTexture via Graphics.Blit if antiAliasing > 1
    let aa = a.get_i32(rt, "antiAliasing").unwrap_or(1);
    let mut temp_resolve_rt: *mut Il2CppObject = ptr::null_mut();
    let read_rt = if aa > 1 {
        let mut w = width;
        let mut h = height;
        let mut d: i32 = 0;
        let get_tmp = a.find_method_by_param_types(
            rt_cls,
            "GetTemporary",
            &["System.Int32", "System.Int32", "System.Int32"],
        )?;
        temp_resolve_rt = a.invoke_raw(
            get_tmp,
            ptr::null_mut(),
            &[
                &mut w as *mut i32 as *mut c_void,
                &mut h as *mut i32 as *mut c_void,
                &mut d as *mut i32 as *mut c_void,
            ],
        )?;
        let gfx_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.Graphics")?;
        let blit_m = a.find_method_by_param_types(
            gfx_cls,
            "Blit",
            &["UnityEngine.Texture", "UnityEngine.RenderTexture"],
        )?;
        a.invoke_raw(
            blit_m,
            ptr::null_mut(),
            &[rt as *mut c_void, temp_resolve_rt as *mut c_void],
        )?;
        temp_resolve_rt
    } else {
        rt
    };

    let prev_active = a
        .invoke_static(rt_cls, "get_active", &[])
        .unwrap_or(ptr::null_mut());
    a.invoke_static(rt_cls, "set_active", &[read_rt as *mut c_void])?;

    let res = (|| -> Result<Vec<u8>> {
        let tex = a.alloc_object(tex_cls)?;
        let ctor2 =
            a.find_method_by_param_types(tex_cls, ".ctor", &["System.Int32", "System.Int32"])?;
        let mut w = width;
        let mut h = height;
        a.invoke_raw(
            ctor2,
            tex as *mut c_void,
            &[
                &mut w as *mut i32 as *mut c_void,
                &mut h as *mut i32 as *mut c_void,
            ],
        )?;

        let mut rect = UnityRect {
            x: 0.0,
            y: 0.0,
            width: width as f32,
            height: height as f32,
        };
        let mut dx: i32 = 0;
        let mut dy: i32 = 0;
        let mut mip: u8 = 0;
        let read_m = a.find_method(tex_cls, "ReadPixels", 4)?;
        let apply_m = a.find_method(tex_cls, "Apply", 2)?;
        let _ = a.invoke_raw(
            read_m,
            tex as *mut c_void,
            &[
                &mut rect as *mut UnityRect as *mut c_void,
                &mut dx as *mut i32 as *mut c_void,
                &mut dy as *mut i32 as *mut c_void,
                &mut mip as *mut u8 as *mut c_void,
            ],
        );

        if flip_y {
            let get_px = a.find_method(tex_cls, "GetPixels32", 0)?;
            let set_px = a.find_method_by_param_types(
                tex_cls,
                "SetPixels32",
                &["UnityEngine.Color32[]"],
            )?;
            let px_arr = a.invoke_raw(get_px, tex as *mut c_void, &[])?;
            if !px_arr.is_null() {
                unsafe {
                    let hdr = (a.array_object_header_size)() as usize;
                    let buf = (px_arr as *mut u8).add(hdr) as *mut u32;
                    let w_u = width as usize;
                    let h_u = height as usize;
                    for y in 0..(h_u / 2) {
                        for x in 0..w_u {
                            let top = y * w_u + x;
                            let bot = (h_u - 1 - y) * w_u + x;
                            ptr::swap(buf.add(top), buf.add(bot));
                        }
                    }
                }
                let _ = a.invoke_raw(set_px, tex as *mut c_void, &[px_arr as *mut c_void]);
            }
        }

        let mut upd_mip: u8 = 0;
        let mut no_read: u8 = 0;
        let _ = a.invoke_raw(
            apply_m,
            tex as *mut c_void,
            &[
                &mut upd_mip as *mut u8 as *mut c_void,
                &mut no_read as *mut u8 as *mut c_void,
            ],
        );

        let img_conv_cls = a.find_class(
            "UnityEngine.ImageConversionModule",
            "UnityEngine.ImageConversion",
        )?;
        let png_arr = a.invoke_static(img_conv_cls, "EncodeToPNG", &[tex as *mut c_void]);
        let _ = a.invoke_raw(destroy_m, ptr::null_mut(), &[tex as *mut c_void]);
        a.read_byte_array(png_arr?)
    })();

    let _ = a.invoke_static(rt_cls, "set_active", &[prev_active as *mut c_void]);
    if !temp_resolve_rt.is_null() {
        let rel_m = a.find_method(rt_cls, "ReleaseTemporary", 1)?;
        let _ = a.invoke_raw(rel_m, ptr::null_mut(), &[temp_resolve_rt as *mut c_void]);
    }
    res
}

pub fn capture_screenshot(params: &Value) -> Result<Value> {
    let view = params
        .get("view")
        .and_then(|v| v.as_str())
        .unwrap_or("front")
        .to_ascii_lowercase();
    let size = params
        .get("size")
        .and_then(|v| v.as_i64())
        .unwrap_or(768)
        .clamp(256, 2048) as i32;
    let msaa = params
        .get("msaa")
        .and_then(|v| v.as_i64())
        .unwrap_or(4)
        .clamp(1, 8) as i32;
    let ortho = params
        .get("ortho")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let fov_deg = params
        .get("fov")
        .and_then(|v| v.as_f64())
        .unwrap_or(24.0)
        .clamp(4.0, 90.0) as f32;
    let custom_yaw = params.get("yaw").and_then(|v| v.as_f64()).map(|n| n as f32);
    let pitch_deg = params
        .get("pitch")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0)
        .clamp(-75.0, 75.0) as f32;
    let zoom = params
        .get("zoom")
        .and_then(|v| v.as_f64())
        .unwrap_or(1.0)
        .clamp(0.25, 5.0) as f32;
    let y_offset = params
        .get("y_offset")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0)
        .clamp(-2.0, 2.0) as f32;
    let transparent = params
        .get("transparent")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let return_base64 = params
        .get("return_base64")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let out_path = params.get("path").and_then(|v| v.as_str());
    let expected = check_expected_token(params).map(|s| s.to_string());

    let (png_bytes, w, h, token) = crate::run_on_main_thread(|a| {
        if view == "ui" {
            let _ = crate::ops::state::find_main_vm(a)?;
            let scr_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.Screen")?;
            let sw = a
                .invoke_static(scr_cls, "get_width", &[])
                .and_then(|b| a.unbox::<i32>(b))
                .unwrap_or(1280)
                .max(64);
            let sh = a
                .invoke_static(scr_cls, "get_height", &[])
                .and_then(|b| a.unbox::<i32>(b))
                .unwrap_or(720)
                .max(64);
            let rt_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.RenderTexture")?;
            let get_tmp = a.find_method_by_param_types(
                rt_cls,
                "GetTemporary",
                &["System.Int32", "System.Int32", "System.Int32"],
            )?;
            let mut w_mut = sw;
            let mut h_mut = sh;
            let mut depth: i32 = 24;
            let rt = a.invoke_raw(
                get_tmp,
                ptr::null_mut(),
                &[
                    &mut w_mut as *mut i32 as *mut c_void,
                    &mut h_mut as *mut i32 as *mut c_void,
                    &mut depth as *mut i32 as *mut c_void,
                ],
            )?;
            let cap_cls = a.find_class(
                "UnityEngine.ScreenCaptureModule",
                "UnityEngine.ScreenCapture",
            )?;
            let _ = a.invoke_static(
                cap_cls,
                "CaptureScreenshotIntoRenderTexture",
                &[rt as *mut c_void],
            );
            let bytes = render_rt_to_png(a, rt, sw, sh, true);
            let rel_m = a.find_method(rt_cls, "ReleaseTemporary", 1)?;
            let _ = a.invoke_raw(rel_m, ptr::null_mut(), &[rt as *mut c_void]);
            return Ok((bytes?, sw, sh, String::from("ui")));
        }

        let m = resolve_live_model(a, expected.as_deref())?;
        clear_hair_guides(a, &m);

        let rt_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.RenderTexture")?;
        let uobj_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.Object")?;
        let destroy_m = a.find_method(uobj_cls, "DestroyImmediate", 1)?;

        if view == "viewport" {
            let cam_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.Camera")?;
            let all_cams = a.invoke_static(cam_cls, "get_allCameras", &[])?;
            for cam in a.read_ref_array(all_cams) {
                if cam.is_null() {
                    continue;
                }
                let cname = a.get_string(cam, "name")?.unwrap_or_default();
                if cname == "NormalLayerCamera" {
                    let tt = a.get_obj(cam, "targetTexture")?;
                    if !tt.is_null() {
                        let rw = a.get_i32(tt, "width")?;
                        let rh = a.get_i32(tt, "height")?;
                        let bytes = render_rt_to_png(a, tt, rw, rh, false)?;
                        return Ok((bytes, rw, rh, m.token));
                    }
                }
            }
            bail!("NormalLayerCamera targetTexture not found for viewport capture");
        }

        if view == "photo" {
            let photo = a.get_field_ptr(m.edit_root, "obsoleteLegacyPhotoBoothViewModel")?;
            if photo.is_null() || !a.get_bool(photo, "IsActive").unwrap_or(false) {
                bail!("PHOTO_MODE_REQUIRED: call set_preview_mode(mode='photo') first");
            }
            let cam = a.get_obj(photo, "PhotoBoothCamera")?;
            let old_tt = a.get_obj(cam, "targetTexture")?;
            let rt = a.alloc_object(rt_cls)?;
            let ctor3 = a.find_method_by_param_types(
                rt_cls,
                ".ctor",
                &["System.Int32", "System.Int32", "System.Int32"],
            )?;
            let mut sz = size;
            let mut d: i32 = 24;
            a.invoke_raw(
                ctor3,
                rt as *mut c_void,
                &[
                    &mut sz as *mut i32 as *mut c_void,
                    &mut sz as *mut i32 as *mut c_void,
                    &mut d as *mut i32 as *mut c_void,
                ],
            )?;
            a.invoke(rt, "Create", &[])?;
            a.invoke(cam, "set_targetTexture", &[rt as *mut c_void])?;
            let render_res = a.invoke(cam, "Render", &[]);
            let bytes_res = render_res.and_then(|_| render_rt_to_png(a, rt, size, size, false));
            let _ = a.invoke(cam, "set_targetTexture", &[old_tt as *mut c_void]);
            let _ = a.invoke(rt, "Release", &[]);
            let _ = a.invoke_raw(destroy_m, ptr::null_mut(), &[rt as *mut c_void]);
            return Ok((bytes_res?, size, size, m.token));
        }

        // Dedicated offscreen bounding-box camera for deterministic multi-angle inspection!
        let common3d = a.get_obj(m.global_bus, "Common3D")?;
        let avatar_cam = a.get_obj(common3d, "AvatarCamera")?;
        let body = a.get_field_ptr(avatar_cam, "_body")?;
        let tmpl = a.get_field_ptr(body, "_templateCamera")?;
        let primary_cam = a.get_obj(tmpl, "PrimaryCamera")?;

        let go_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.GameObject")?;
        let cam_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.Camera")?;
        let go = a.alloc_object(go_cls)?;
        let go_name = a.new_string("VRoidCtlOffscreenCapture");
        let go_ctor = a.find_method_by_param_types(go_cls, ".ctor", &["System.String"])?;
        a.invoke_raw(go_ctor, go as *mut c_void, &[go_name as *mut c_void])?;

        let cam_ty = a.system_type(cam_cls)?;
        let add_comp = a.find_method_by_param_types(go_cls, "AddComponent", &["System.Type"])?;
        let cam = a.invoke_raw(add_comp, go as *mut c_void, &[cam_ty as *mut c_void])?;

        let rt = a.alloc_object(rt_cls)?;
        let ctor3 = a.find_method_by_param_types(
            rt_cls,
            ".ctor",
            &["System.Int32", "System.Int32", "System.Int32"],
        )?;
        let mut sz = size;
        let mut d: i32 = 24;
        a.invoke_raw(
            ctor3,
            rt as *mut c_void,
            &[
                &mut sz as *mut i32 as *mut c_void,
                &mut sz as *mut i32 as *mut c_void,
                &mut d as *mut i32 as *mut c_void,
            ],
        )?;
        if msaa > 1 && a.has_method(rt, "set_antiAliasing", 1) {
            let _ = a.set_i32(rt, "antiAliasing", msaa);
        }
        a.invoke(rt, "Create", &[])?;

        let out_res = (|| -> Result<Vec<u8>> {
            a.invoke(cam, "CopyFrom", &[primary_cam as *mut c_void])?;
            a.set_bool(cam, "enabled", false)?;
            a.invoke(cam, "set_targetTexture", &[rt as *mut c_void])?;
            if transparent {
                let _ = a.set_i32(cam, "clearFlags", 2); // SolidColor
                let mut bg = ColorRgba {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                };
                let _ = a.invoke(
                    cam,
                    "set_backgroundColor",
                    &[&mut bg as *mut ColorRgba as *mut c_void],
                );
            }

            let face = a.get_obj(m.edit_root, "FaceEditor")?;
            let face_smr = a.invoke(face, "GetFaceSMR", &[])?;
            if face_smr.is_null() {
                bail!("FaceSMR is null (model still rebuilding)");
            }
            let b_box = a.invoke(face_smr, "get_bounds", &[])?;
            let b = a.unbox::<UnityBounds>(b_box)?;

            let cx = b.center.x;
            let mut cy = b.center.y;
            let cz = b.center.z;
            let mut radius = b.extents.y.max(b.extents.x) * 1.72;

            let (region_mode, angle_part) = if let Some(rest) = view.strip_prefix("full_") {
                ("full", rest)
            } else if let Some(rest) = view.strip_prefix("upper_") {
                ("upper", rest)
            } else {
                ("face", view.as_str())
            };

            let top = b.center.y + b.extents.y * 1.35;
            match region_mode {
                "full" => {
                    cy = top * 0.50;
                    radius = top * 0.62;
                }
                "upper" => {
                    cy = top * 0.72;
                    radius = top * 0.34;
                }
                _ => {
                    if angle_part == "head" {
                        cy += b.extents.y * 0.12;
                        radius *= 1.30;
                    }
                }
            }
            cy += y_offset;
            radius /= zoom;

            let yaw_deg: f32 = if let Some(yw) = custom_yaw {
                yw
            } else {
                match angle_part {
                    "front" | "head" => 0.0,
                    "three_quarter" | "3q" | "three_quarter_right" | "3q_right" => 36.0,
                    "three_quarter_left" | "3q_left" => -36.0,
                    "side" | "side_right" | "profile" | "right" => 90.0,
                    "side_left" | "left" => -90.0,
                    "back" => 180.0,
                    other => bail!(
                        "UNSUPPORTED_VIEW '{view}' (unknown angle '{other}'; expected front, three_quarter, three_quarter_left, side, side_left, back, full_*, upper_*, viewport, photo, ui)"
                    ),
                }
            };

            let distance = if ortho {
                a.set_bool(cam, "orthographic", true)?;
                a.set_f32(cam, "orthographicSize", radius)?;
                (radius * 4.0).max(2.5)
            } else {
                a.set_bool(cam, "orthographic", false)?;
                a.set_f32(cam, "fieldOfView", fov_deg)?;
                let half_fov_rad = (fov_deg * 0.5).to_radians();
                radius / half_fov_rad.tan()
            };

            let yaw_rad = yaw_deg.to_radians();
            let pitch_rad = pitch_deg.to_radians();
            let horiz = distance * pitch_rad.cos();
            let mut cam_pos = Vec3 {
                x: cx + horiz * yaw_rad.sin(),
                y: cy + distance * pitch_rad.sin(),
                z: cz + horiz * yaw_rad.cos(),
            };
            let mut look_target = Vec3 {
                x: cx,
                y: cy,
                z: cz,
            };
            let mut up = Vec3 {
                x: 0.0,
                y: 1.0,
                z: 0.0,
            };

            let tf = a.get_obj(cam, "transform")?;
            let tf_cls = unsafe { (a.object_get_class)(tf) };
            let set_pos = a.find_method(tf_cls, "set_position", 1)?;
            let look_at = a.find_method_by_param_types(
                tf_cls,
                "LookAt",
                &["UnityEngine.Vector3", "UnityEngine.Vector3"],
            )?;
            a.invoke_raw(
                set_pos,
                tf as *mut c_void,
                &[&mut cam_pos as *mut Vec3 as *mut c_void],
            )?;
            a.invoke_raw(
                look_at,
                tf as *mut c_void,
                &[
                    &mut look_target as *mut Vec3 as *mut c_void,
                    &mut up as *mut Vec3 as *mut c_void,
                ],
            )?;

            a.invoke(cam, "Render", &[])?;
            render_rt_to_png(a, rt, size, size, false)
        })();

        let _ = a.invoke(rt, "Release", &[]);
        let _ = a.invoke_raw(destroy_m, ptr::null_mut(), &[rt as *mut c_void]);
        let _ = a.invoke_raw(destroy_m, ptr::null_mut(), &[go as *mut c_void]);

        Ok((out_res?, size, size, m.token))
    })?;

    let mut saved_file: Option<String> = None;
    if let Some(p_str) = out_path {
        let mut pb = Path::new(p_str).to_path_buf();
        if pb.extension().is_none() {
            pb.set_extension("png");
        }
        if pb.is_relative() {
            pb = std::env::current_dir()?.join(pb);
        }
        if let Some(parent) = pb.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        std::fs::write(&pb, &png_bytes)?;
        saved_file = Some(pb.to_string_lossy().into_owned());
    }

    let mut resp = json!({
        "ok": true,
        "view": view,
        "ortho": ortho,
        "fov": if ortho { Value::Null } else { json!(fov_deg) },
        "zoom": zoom,
        "transparent": transparent,
        "width": w,
        "height": h,
        "bytes": png_bytes.len(),
        "mime_type": "image/png",
        "model_token": token,
    });
    if let Some(sf) = saved_file {
        resp["path"] = json!(sf);
    }
    if return_base64 {
        resp["base64"] = json!(base64::engine::general_purpose::STANDARD.encode(&png_bytes));
    }
    Ok(resp)
}

pub fn set_preview_mode(params: &Value) -> Result<Value> {
    let mode = params
        .get("mode")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Missing 'mode' ('edit' or 'photo')"))?
        .to_ascii_lowercase();
    let expected = check_expected_token(params).map(|s| s.to_string());

    let res = crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        let photo = a.get_field_ptr(m.edit_root, "obsoleteLegacyPhotoBoothViewModel")?;
        let is_active = !photo.is_null() && a.get_bool(photo, "IsActive").unwrap_or(false);

        match mode.as_str() {
            "photo" => {
                if !is_active {
                    a.invoke(m.edit_root, "EnterToPhotoBooth", &[])?;
                }
            }
            "edit" => {
                if is_active {
                    let active_scr = a.get_obj(m.screen_nav, "ActiveScreen")?;
                    if !active_scr.is_null()
                        && a.obj_full_name(active_scr) != "VRoid.Studio.EditRootScreen.ViewModel"
                    {
                        let mut anim: u8 = 0;
                        a.invoke(
                            m.screen_nav,
                            "Pop",
                            &[
                                active_scr as *mut c_void,
                                &mut anim as *mut u8 as *mut c_void,
                            ],
                        )?;
                    }
                }
            }
            other => bail!("INVALID_PREVIEW_MODE '{other}' (expected 'edit' or 'photo')"),
        }
        Ok(json!({
            "ok": true,
            "mode": mode,
            "model_token": m.token,
        }))
    })?;

    wait_until_settled(3, Duration::from_secs(20))?;
    Ok(res)
}

fn create_mres_signal_delegate(
    a: &Il2CppApi,
) -> Result<(*mut Il2CppObject, *mut Il2CppObject)> {
    let mres_cls = a.find_class("mscorlib", "System.Threading.ManualResetEventSlim")?;
    let event = a.alloc_object(mres_cls)?;
    let ctor0 = a.find_method(mres_cls, ".ctor", 0)?;
    a.invoke_raw(ctor0, event as *mut c_void, &[])?;

    let mres_ty = a.system_type(mres_cls)?;
    let type_cls = a.find_class("mscorlib", "System.Type")?;
    let empty_types = unsafe { (a.array_new)(type_cls, 0) };
    let get_method = a.find_method_by_param_types(
        unsafe { (a.object_get_class)(mres_ty) },
        "GetMethod",
        &["System.String", "System.Type[]"],
    )?;
    let s_set = a.new_string("Set");
    let set_mi = a.invoke_raw(
        get_method,
        mres_ty as *mut c_void,
        &[s_set as *mut c_void, empty_types as *mut c_void],
    )?;

    let action_cls = a.find_class("mscorlib", "System.Action")?;
    let action_ty = a.system_type(action_cls)?;
    let del_cls = a.find_class("mscorlib", "System.Delegate")?;
    let create_del = a.find_method_by_param_types(
        del_cls,
        "CreateDelegate",
        &["System.Type", "System.Object", "System.Reflection.MethodInfo"],
    )?;
    let action_del = a.invoke_raw(
        create_del,
        ptr::null_mut(),
        &[
            action_ty as *mut c_void,
            event as *mut c_void,
            set_mi as *mut c_void,
        ],
    )?;
    Ok((event, action_del))
}

fn create_progress_delegate(
    a: &Il2CppApi,
    export_method: *const crate::il2cpp::MethodInfo,
) -> Result<(*mut Il2CppObject, *mut Il2CppObject)> {
    // Parameter #8 of ExportVRM0/ExportVRM1 is System.Action<double>
    let action_dbl_pty = unsafe { (a.method_get_param)(export_method, 8) };
    let action_dbl_cls = unsafe { (a.class_from_il2cpp_type)(action_dbl_pty) };
    let action_dbl_ty = a.system_type(action_dbl_cls)?;

    // Build a managed method target accepting (double) with void return: List<double>.Add(double) returns void.
    // Find List<double> or create via Type.MakeGenericType:
    let type_cls = a.find_class("mscorlib", "System.Type")?;
    let list_open_cls = a.find_class("mscorlib", "System.Collections.Generic.List`1")?;
    let list_open_ty = a.system_type(list_open_cls)?;
    let dbl_cls = a.find_class("mscorlib", "System.Double")?;
    let dbl_ty = a.system_type(dbl_cls)?;

    let one_type = unsafe { (a.array_new)(type_cls, 1) };
    unsafe {
        let hdr = (a.array_object_header_size)() as usize;
        let slot = (one_type as *mut u8).add(hdr) as *mut *mut Il2CppObject;
        *slot = dbl_ty;
    }
    let make_gen_base = a.find_method_by_param_types(
        unsafe { (a.object_get_class)(list_open_ty) },
        "MakeGenericType",
        &["System.Type[]"],
    )?;
    let make_gen = unsafe {
        let vm = (a.object_get_virtual_method)(list_open_ty, make_gen_base);
        if vm.is_null() { make_gen_base } else { vm }
    };
    let list_dbl_ty = a.invoke_raw(
        make_gen,
        list_open_ty as *mut c_void,
        &[one_type as *mut c_void],
    )?;

    let activator_cls = a.find_class("mscorlib", "System.Activator")?;
    let create_inst =
        a.find_method_by_param_types(activator_cls, "CreateInstance", &["System.Type"])?;
    let list_inst = a.invoke_raw(create_inst, ptr::null_mut(), &[list_dbl_ty as *mut c_void])?;

    let get_method_base = a.find_method_by_param_types(
        unsafe { (a.object_get_class)(list_dbl_ty) },
        "GetMethod",
        &["System.String", "System.Type[]"],
    )?;
    let get_method = unsafe {
        let vm = (a.object_get_virtual_method)(list_dbl_ty, get_method_base);
        if vm.is_null() { get_method_base } else { vm }
    };
    let s_add = a.new_string("Add");
    let add_mi = a.invoke_raw(
        get_method,
        list_dbl_ty as *mut c_void,
        &[s_add as *mut c_void, one_type as *mut c_void],
    )?;

    let del_cls = a.find_class("mscorlib", "System.Delegate")?;
    let create_del = a.find_method_by_param_types(
        del_cls,
        "CreateDelegate",
        &["System.Type", "System.Object", "System.Reflection.MethodInfo"],
    )?;
    let prog_del = a.invoke_raw(
        create_del,
        ptr::null_mut(),
        &[
            action_dbl_ty as *mut c_void,
            list_inst as *mut c_void,
            add_mi as *mut c_void,
        ],
    )?;
    Ok((list_inst, prog_del))
}

pub fn export_vrm(params: &Value) -> Result<Value> {
    let raw_path = params
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Missing output .vrm 'path'"))?;
    let mut target_path = Path::new(raw_path).to_path_buf();
    if target_path.extension().is_none() {
        target_path.set_extension("vrm");
    }
    if target_path.is_relative() {
        target_path = std::env::current_dir()?.join(target_path);
    }
    let overwrite = params
        .get("overwrite")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    if target_path.exists() && !overwrite {
        bail!(
            "FILE_EXISTS: '{}' already exists (pass overwrite=true to overwrite)",
            target_path.display()
        );
    }
    if let Some(parent) = target_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let clean_path = target_path
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();

    let vrm_version = match params.get("version") {
        Some(Value::Number(n)) => {
            let f = n.as_f64().unwrap_or(1.0);
            if f < 0.5 { 0 } else { 1 }
        }
        Some(Value::String(s)) => {
            if s.starts_with('0') { 0 } else { 1 }
        }
        _ => 1,
    };

    let title_override = params
        .get("title")
        .or_else(|| params.get("name"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let author_override = params
        .get("author")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let ver_override = params
        .get("model_version")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let hair_combine = params.get("hair_combination").and_then(|v| v.as_bool());
    let shrink_texture = params
        .get("shrink_texture")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mesh_opt = params
        .get("mesh_optimization")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let expected = check_expected_token(params).map(|s| s.to_string());

    // Step 1: Enter VRM Export screen
    let token = crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        ensure_edit_screen(a, &m)?;
        clear_hair_guides(a, &m);
        a.invoke(m.edit_root, "EnterToVRMExport", &[])?;
        Ok(m.token)
    })?;

    // Step 2: Wait until ExportSettings is ready and preview baking finishes
    let prep_deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let ready = crate::run_on_main_thread(|a| {
            let m = resolve_live_model(a, None)?;
            let booth = a.get_field_ptr(m.edit_root, "obsoleteLegacyPhotoBoothViewModel")?;
            if booth.is_null() || !a.get_bool(booth, "IsActive").unwrap_or(false) {
                return Ok(false);
            }
            let settings = a.get_obj(booth, "ExportSettings")?;
            if settings.is_null() {
                return Ok(false);
            }
            let blocking = a
                .get_field_val::<u8>(booth, "_isBlockingUpdateExportPreview")
                .unwrap_or(1)
                != 0;
            Ok(!blocking)
        })?;
        if ready {
            break;
        }
        if Instant::now() >= prep_deadline {
            bail!("TIMEOUT waiting for VRM Export screen preview preparation");
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    // Step 3: Start ExportVRM0 / ExportVRM1 coroutine
    let start_res = crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, None)?;
        let booth = a.get_field_ptr(m.edit_root, "obsoleteLegacyPhotoBoothViewModel")?;
        let settings = a.get_obj(booth, "ExportSettings")?;
        let app_state = a.get_obj(a.get_obj(m.context, "ActiveModel")?, "AppState")?;

        let (meta_obj, final_title, final_author) = if vrm_version == 0 {
            let src = a.get_obj(app_state, "Vrm0Export")?;
            let dlg_meta = a.get_obj(settings, "VRM0MetaData")?;
            let meta_cls = a.find_class("", "VRM.glTF_VRM_Meta")?;
            let meta = a.alloc_object(meta_cls)?;
            a.invoke(meta, ".ctor", &[])?;

            let read_src = |field: &str| -> String {
                a.get_field_ptr(src, &format!("<{field}>k__BackingField"))
                    .ok()
                    .and_then(|s| a.read_string(s))
                    .unwrap_or_default()
            };
            let title = title_override
                .clone()
                .or_else(|| {
                    let s = read_src("Title");
                    if s.is_empty() { None } else { Some(s) }
                })
                .unwrap_or_else(|| "VRoid Character".into());
            let author = author_override
                .clone()
                .or_else(|| {
                    let s = read_src("Author");
                    if s.is_empty() { None } else { Some(s) }
                })
                .unwrap_or_else(|| "vrm-ctl".into());
            let ver = ver_override
                .clone()
                .or_else(|| {
                    let s = read_src("Version");
                    if s.is_empty() { None } else { Some(s) }
                })
                .unwrap_or_else(|| "1.0".into());

            a.set_field_ptr(meta, "title", a.new_string(&title))?;
            a.set_field_ptr(meta, "author", a.new_string(&author))?;
            a.set_field_ptr(meta, "version", a.new_string(&ver))?;
            for (dst_f, src_f) in [
                ("contactInformation", "ContactInformation"),
                ("reference", "Reference"),
                ("otherPermissionUrl", "OtherPermissionUrl"),
                ("otherLicenseUrl", "OtherLicenseUrl"),
            ] {
                a.set_field_ptr(meta, dst_f, a.new_string(&read_src(src_f)))?;
            }
            let tex_idx: i32 = if !dlg_meta.is_null() {
                a.get_field_val::<i32>(dlg_meta, "texture").unwrap_or(-1)
            } else {
                -1
            };
            a.set_field_val(meta, "texture", &tex_idx)?;
            (meta, title, author)
        } else {
            let src = a.get_obj(app_state, "Vrm1Export")?;
            let dlg_meta = a.get_obj(settings, "VRM10MetaData")?;
            let meta_cls = a.find_class("", "UniVRM10.VRM10ObjectMeta")?;
            let meta = a.alloc_object(meta_cls)?;
            a.invoke(meta, ".ctor", &[])?;

            let read_src = |field: &str| -> String {
                a.get_field_ptr(src, &format!("<{field}>k__BackingField"))
                    .ok()
                    .and_then(|s| a.read_string(s))
                    .unwrap_or_default()
            };
            let title = title_override
                .clone()
                .or_else(|| {
                    let s = read_src("Name");
                    if s.is_empty() { None } else { Some(s) }
                })
                .unwrap_or_else(|| "VRoid Character".into());
            let author = author_override
                .clone()
                .or_else(|| {
                    let s = read_src("Authors");
                    if s.is_empty() { None } else { Some(s) }
                })
                .unwrap_or_else(|| "vrm-ctl".into());
            let ver = ver_override
                .clone()
                .or_else(|| {
                    let s = read_src("Version");
                    if s.is_empty() { None } else { Some(s) }
                })
                .unwrap_or_else(|| "1.0".into());

            a.set_field_ptr(meta, "Name", a.new_string(&title))?;
            a.set_field_ptr(meta, "Version", a.new_string(&ver))?;
            for f in [
                "CopyrightInformation",
                "ContactInformation",
                "ThirdPartyLicenses",
                "OtherLicenseUrl",
            ] {
                a.set_field_ptr(meta, f, a.new_string(&read_src(f)))?;
            }

            // Populate Authors List<string>
            let mut authors_list = a.get_field_ptr(meta, "Authors")?;
            if authors_list.is_null() {
                let af = a.find_field(meta_cls, "Authors")?;
                let list_str_cls =
                    unsafe { (a.class_from_il2cpp_type)((a.field_get_type)(af)) };
                authors_list = a.alloc_object(list_str_cls)?;
                a.invoke(authors_list, ".ctor", &[])?;
                a.set_field_ptr(meta, "Authors", authors_list)?;
            } else if a.has_method(authors_list, "Clear", 0) {
                let _ = a.invoke(authors_list, "Clear", &[]);
            }
            for part in author.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
                let s_part = a.new_string(part);
                a.invoke(authors_list, "Add", &[s_part as *mut c_void])?;
            }

            let mut refs_list = a.get_field_ptr(meta, "References")?;
            if refs_list.is_null() {
                let rf = a.find_field(meta_cls, "References")?;
                let list_str_cls =
                    unsafe { (a.class_from_il2cpp_type)((a.field_get_type)(rf)) };
                refs_list = a.alloc_object(list_str_cls)?;
                a.invoke(refs_list, ".ctor", &[])?;
                a.set_field_ptr(meta, "References", refs_list)?;
            }

            for enum_f in [
                "AvatarPermission",
                "CommercialUsage",
                "CreditNotation",
                "Modification",
            ] {
                if let Ok(iv) =
                    a.get_field_val::<i32>(src, &format!("<{enum_f}>k__BackingField"))
                {
                    let _ = a.set_field_val(meta, enum_f, &iv);
                }
            }
            for bool_f in [
                "ViolentUsage",
                "SexualUsage",
                "PoliticalOrReligiousUsage",
                "AntisocialOrHateUsage",
                "Redistribution",
            ] {
                if let Ok(bv) =
                    a.get_field_val::<u8>(src, &format!("<{bool_f}>k__BackingField"))
                {
                    let _ = a.set_field_val(meta, bool_f, &bv);
                }
            }
            if !dlg_meta.is_null() {
                if let Ok(thumb) = a.get_field_ptr(dlg_meta, "Thumbnail") {
                    if !thumb.is_null() {
                        let _ = a.set_field_ptr(meta, "Thumbnail", thumb);
                    }
                }
            }
            (meta, title, author)
        };

        let booth_cls = unsafe { (a.object_get_class)(booth) };
        let export_m_name = if vrm_version == 0 {
            "ExportVRM0"
        } else {
            "ExportVRM1"
        };
        let export_m = a.find_method(booth_cls, export_m_name, 9)?;

        let (ok_ev, ok_del) = create_mres_signal_delegate(a)?;
        let (fail_ev, fail_del) = create_mres_signal_delegate(a)?;
        let (prog_list_opt, prog_del) = match create_progress_delegate(a, export_m) {
            Ok((pl, pd)) => (Some(GcHandle::new(pl)?), pd),
            Err(_) => (None, ptr::null_mut()),
        };

        let default_hair = a
            .get_field_val::<u8>(settings, "isEnableHairCombination")
            .unwrap_or(1)
            != 0;
        let mut hair_flag: u8 = if hair_combine.unwrap_or(default_hair) {
            1
        } else {
            0
        };
        let mut shrink_flag: u8 = if shrink_texture { 1 } else { 0 };
        let mut reduction_mode: i32 = 0; // MaterialReductionMode.None = 0
        let mut opt_flag: u8 = if mesh_opt { 1 } else { 0 };
        let s_out = a.new_string(&clean_path);

        let routine = a.invoke_raw(
            export_m,
            booth as *mut c_void,
            &[
                s_out as *mut c_void,
                meta_obj as *mut c_void,
                &mut hair_flag as *mut u8 as *mut c_void,
                &mut shrink_flag as *mut u8 as *mut c_void,
                &mut reduction_mode as *mut i32 as *mut c_void,
                &mut opt_flag as *mut u8 as *mut c_void,
                ok_del as *mut c_void,
                fail_del as *mut c_void,
                prog_del as *mut c_void,
            ],
        )?;

        let go_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.GameObject")?;
        let go = a.alloc_object(go_cls)?;
        let go_name = a.new_string("VRoidCtlVrmExportRunner");
        let go_ctor = a.find_method_by_param_types(go_cls, ".ctor", &["System.String"])?;
        a.invoke_raw(go_ctor, go as *mut c_void, &[go_name as *mut c_void])?;

        let le_cls = a.find_class("UnityEngine.UI", "UnityEngine.UI.LayoutElement")?;
        let le_ty = a.system_type(le_cls)?;
        let add_comp = a.find_method_by_param_types(go_cls, "AddComponent", &["System.Type"])?;
        let mb = a.invoke_raw(add_comp, go as *mut c_void, &[le_ty as *mut c_void])?;

        let start_coro = a.find_method_by_param_types(
            unsafe { (a.object_get_class)(mb) },
            "StartCoroutine",
            &["System.Collections.IEnumerator"],
        )?;
        a.invoke_raw(start_coro, mb as *mut c_void, &[routine as *mut c_void])?;
        let prog_del_h = if prog_del.is_null() {
            None
        } else {
            Some(GcHandle::new(prog_del)?)
        };

        Ok((
            GcHandle::new(ok_ev)?,
            GcHandle::new(fail_ev)?,
            GcHandle::new(ok_del)?,
            GcHandle::new(fail_del)?,
            prog_list_opt,
            prog_del_h,
            GcHandle::new(go)?,
            GcHandle::new(meta_obj)?,
            GcHandle::new(routine)?,
            final_title,
            final_author,
        ))
    });

    let leave_export_screen = || {
        let _ = crate::run_on_main_thread(|a| {
            if let Ok(m) = resolve_live_model(a, None) {
                let active_scr = a.get_obj(m.screen_nav, "ActiveScreen")?;
                if !active_scr.is_null()
                    && a.obj_full_name(active_scr) == "VRoid.Studio.VRMExportScreen.ViewModel"
                {
                    let mut anim: u8 = 0;
                    let _ = a.invoke(
                        m.screen_nav,
                        "Pop",
                        &[
                            active_scr as *mut c_void,
                            &mut anim as *mut u8 as *mut c_void,
                        ],
                    );
                }
            }
            Ok(())
        });
    };

    let (
        ok_ev_h,
        fail_ev_h,
        _ok_del_h,
        _fail_del_h,
        _prog_list_h,
        _prog_del_h,
        go_h,
        _meta_h,
        _routine_h,
        final_title,
        final_author,
    ) = match start_res {
        Ok(t) => t,
        Err(e) => {
            leave_export_screen();
            return Err(e);
        }
    };

    // Step 4: Poll export completion
    let exp_deadline = Instant::now() + Duration::from_secs(180);
    let export_outcome = loop {
        let state = crate::run_on_main_thread(|a| {
            let ok_set = a.get_bool(ok_ev_h.target(), "IsSet").unwrap_or(false);
            let fail_set = a.get_bool(fail_ev_h.target(), "IsSet").unwrap_or(false);
            Ok((ok_set, fail_set))
        })?;
        if state.0 {
            break Ok(());
        }
        if state.1 {
            break Err(anyhow!("VRoid ExportVRM{vrm_version} reported failure"));
        }
        if Instant::now() >= exp_deadline {
            break Err(anyhow!("VRM export timed out after 180s"));
        }
        std::thread::sleep(Duration::from_millis(60));
    };

    // Step 5: Cleanup temporary GameObject & pop VRMExportScreen
    let _ = crate::run_on_main_thread(|a| {
        let go = go_h.target();
        if !go.is_null() {
            let uobj_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.Object")?;
            let destroy_m = a.find_method(uobj_cls, "Destroy", 1)?;
            let _ = a.invoke_raw(destroy_m, ptr::null_mut(), &[go as *mut c_void]);
        }
        Ok(())
    });
    leave_export_screen();
    let _ = wait_until_settled(2, Duration::from_secs(15));

    export_outcome?;

    let metadata = std::fs::metadata(&clean_path)
        .map_err(|e| anyhow!("Export finished but output VRM not found at '{clean_path}': {e}"))?;
    let mut header = [0u8; 4];
    if let Ok(mut f) = std::fs::File::open(&clean_path) {
        use std::io::Read;
        let _ = f.read_exact(&mut header);
    }
    let valid_glb = &header == b"glTF";

    Ok(json!({
        "ok": true,
        "path": clean_path,
        "bytes": metadata.len(),
        "valid_glb": valid_glb,
        "vrm_version": if vrm_version == 0 { "0.x" } else { "1.0" },
        "title": final_title,
        "author": final_author,
        "model_token": token,
    }))
}

pub fn decode_image_to_png(params: &Value) -> Result<Value> {
    let path_str = params
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Missing 'path' to image file"))?;
    let raw_bytes = std::fs::read(path_str)
        .map_err(|e| anyhow!("Failed to read image '{}': {e}", path_str))?;

    crate::run_on_main_thread(|a| {
        let tex_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.Texture2D")?;
        let tex = a.alloc_object(tex_cls)?;
        let ctor2 =
            a.find_method_by_param_types(tex_cls, ".ctor", &["System.Int32", "System.Int32"])?;
        let mut w0: i32 = 2;
        let mut h0: i32 = 2;
        a.invoke_raw(
            ctor2,
            tex as *mut c_void,
            &[
                &mut w0 as *mut i32 as *mut c_void,
                &mut h0 as *mut i32 as *mut c_void,
            ],
        )?;

        let img_conv_cls = a.find_class(
            "UnityEngine.ImageConversionModule",
            "UnityEngine.ImageConversion",
        )?;
        let load_m = a.find_method_by_param_types(
            img_conv_cls,
            "LoadImage",
            &["UnityEngine.Texture2D", "System.Byte[]"],
        )?;
        let byte_arr = a.new_byte_array(&raw_bytes)?;
        let ok_box = a.invoke_raw(
            load_m,
            ptr::null_mut(),
            &[tex as *mut c_void, byte_arr as *mut c_void],
        )?;
        let loaded = a.unbox::<u8>(ok_box)? != 0;

        let uobj_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.Object")?;
        let destroy_m = a.find_method(uobj_cls, "DestroyImmediate", 1)?;
        if !loaded {
            let _ = a.invoke_raw(destroy_m, ptr::null_mut(), &[tex as *mut c_void]);
            bail!("Unity ImageConversion.LoadImage failed on '{}'", path_str);
        }

        let width = a.get_i32(tex, "width")?;
        let height = a.get_i32(tex, "height")?;
        let png_arr = a.invoke_static(img_conv_cls, "EncodeToPNG", &[tex as *mut c_void]);
        let _ = a.invoke_raw(destroy_m, ptr::null_mut(), &[tex as *mut c_void]);
        let png_bytes = a.read_byte_array(png_arr?)?;

        Ok(json!({
            "ok": true,
            "width": width,
            "height": height,
            "base64": base64::engine::general_purpose::STANDARD.encode(&png_bytes),
        }))
    })
}
