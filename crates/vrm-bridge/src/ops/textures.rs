use crate::il2cpp::{BitmapSize, Il2CppApi, Il2CppObject};
use crate::ops::hair_acc::{
    clear_hair_guides, collect_hair_nodes, ensure_hair_design_editor, find_material_param_vm,
    normalize_hair_cat, selected_shared_hair_material_id, VALID_HAIR_CATS,
};
use crate::ops::state::{
    check_expected_token, ensure_edit_screen, resolve_live_model, wait_until_settled, LiveModel,
};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::Path;
use std::ptr;
use std::time::Duration;

fn make_editable_image_path(
    a: &Il2CppApi,
    active_model: *mut Il2CppObject,
    tid: &str,
    image_id: &str,
) -> Result<*mut Il2CppObject> {
    if tid.is_empty() || tid == "__base__" || tid == "null" {
        // Resolve the exact EditableImagePath instance constructed by GetHairMaterialQuery
        if let Ok(leaf_d) = a.invoke(active_model, "GetActiveLeafTransferables", &[]) {
            if let Ok(leaf_keys) = a.get_obj(leaf_d, "Keys") {
                if let Ok(mat_ids_col) = a.invoke(
                    active_model,
                    "GetSharedHairMaterialIdsReferredByTransferables",
                    &[leaf_keys as *mut c_void],
                ) {
                    if let (Ok(shm_cls), Ok(q_hm_cls)) = (
                        a.find_class(
                            "VRoidCore",
                            "VRoidCore.Common.SpecificTypes.SharedHairMaterialPath",
                        ),
                        a.find_class(
                            "VRoidCore",
                            "VRoidCore.Editing.Query.AdvancedEdit.GetHairMaterialQuery",
                        ),
                    ) {
                        fn find_eip_in_sec(
                            a: &Il2CppApi,
                            sec: *mut Il2CppObject,
                            target_iid: &str,
                        ) -> Option<*mut Il2CppObject> {
                            if sec.is_null() {
                                return None;
                            }
                            if a.obj_class_name(sec) == "Texture" {
                                if let Ok(eip) = a.get_field_ptr(sec, "editableImagePath") {
                                    if !eip.is_null() {
                                        if a.get_string(eip, "ImageId").ok().flatten().as_deref()
                                            == Some(target_iid)
                                        {
                                            return Some(eip);
                                        }
                                    }
                                }
                            } else if let Ok(children) = a.get_field_ptr(sec, "childSections") {
                                for c in a.enumerate(children).unwrap_or_default() {
                                    if let Some(found) = find_eip_in_sec(a, c, target_iid) {
                                        return Some(found);
                                    }
                                }
                            }
                            None
                        }

                        for mat_id_obj in a.enumerate(mat_ids_col).unwrap_or_default() {
                            let Some(mat_id) = a.read_string(mat_id_obj) else {
                                continue;
                            };
                            let Ok(mat_path) = a.alloc_object(shm_cls) else {
                                continue;
                            };
                            let s_mid = a.new_string(&mat_id);
                            if a.invoke(mat_path, ".ctor", &[s_mid as *mut c_void]).is_err() {
                                continue;
                            }
                            let Ok(q_hm) = a.alloc_object(q_hm_cls) else {
                                continue;
                            };
                            if a.invoke(q_hm, ".ctor", &[mat_path as *mut c_void]).is_err() {
                                continue;
                            }
                            let Ok(hm_res) =
                                a.invoke(q_hm, "Execute", &[active_model as *mut c_void])
                            else {
                                continue;
                            };
                            if let Ok(secs) = a.get_field_ptr(hm_res, "sections") {
                                for s in a.enumerate(secs).unwrap_or_default() {
                                    if let Some(found_eip) = find_eip_in_sec(a, s, image_id) {
                                        return Ok(found_eip);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        bail!("UNKNOWN_BASE_IMAGE_ID: '{image_id}' not found in active SharedHairMaterials (call list_textures first)");
    }

    let img_path_cls = a.find_class(
        "VRoidCore",
        "VRoidCore.Common.SpecificTypes.EditableImagePath",
    )?;
    let img_path = a.alloc_object(img_path_cls)?;
    let s_tid = a.new_string(tid);
    let s_iid = a.new_string(image_id);
    a.invoke(
        img_path,
        ".ctor",
        &[s_tid as *mut c_void, s_iid as *mut c_void],
    )?;
    Ok(img_path)
}

fn map_hair_material_categories(a: &Il2CppApi, m: &LiveModel) -> HashMap<String, Vec<String>> {
    let mut mat_to_cats: HashMap<String, Vec<String>> = HashMap::new();
    for &cat in VALID_HAIR_CATS {
        let Ok(design) = ensure_hair_design_editor(a, m, cat) else {
            continue;
        };
        let Ok(nodes) = collect_hair_nodes(a, design) else {
            continue;
        };
        for (n_obj, _, parent) in nodes {
            if parent.is_some() {
                continue;
            }
            if let Some(mp_vm) = find_material_param_vm(a, design, n_obj) {
                if let Some(mid) = selected_shared_hair_material_id(a, mp_vm) {
                    let list = mat_to_cats.entry(mid).or_default();
                    if !list.iter().any(|c| c == cat) {
                        list.push(cat.to_string());
                    }
                }
            }
        }
    }
    clear_hair_guides(a, m);
    mat_to_cats
}

fn unlock_textures_in_model(
    a: &Il2CppApi,
    m: &LiveModel,
    slot_filter: Option<&str>,
    per_hair_category: bool,
) -> Result<Value> {
    ensure_edit_screen(a, m)?;
    let sf = slot_filter.unwrap_or("all").to_ascii_lowercase();
    let do_all = sf.is_empty() || sf == "all";
    let do_hair = do_all
        || sf.contains("hair")
        || VALID_HAIR_CATS
            .iter()
            .any(|c| c.eq_ignore_ascii_case(&sf))
        || normalize_hair_cat(&sf).is_ok();

    let mut unlocked_hair_cats = Vec::new();
    let mut unlocked_groups = Vec::new();

    if do_hair {
        let target_hair_cats: Vec<&'static str> = if let Ok(exact_cat) = normalize_hair_cat(&sf) {
            vec![exact_cat]
        } else {
            VALID_HAIR_CATS.to_vec()
        };

        let mut claimed_mats: HashSet<String> = HashSet::new();
        for cat in target_hair_cats {
            let Ok(design) = ensure_hair_design_editor(a, m, cat) else {
                continue;
            };
            let Ok(nodes) = collect_hair_nodes(a, design) else {
                continue;
            };
            let roots: Vec<(*mut Il2CppObject, String)> = nodes
                .into_iter()
                .filter(|(_, _, parent)| parent.is_none())
                .map(|(n, id, _)| (n, id))
                .collect();
            if roots.is_empty() {
                continue;
            }

            let mut cat_mat_id: Option<String> = None;
            for (idx, (n_obj, _)) in roots.iter().enumerate() {
                let Some(mp_vm) = find_material_param_vm(a, design, *n_obj) else {
                    continue;
                };
                if a.has_method(mp_vm, "set_IsOverriding", 1) {
                    let _ = a.set_bool(mp_vm, "IsOverriding", true);
                }
                let cur_id = selected_shared_hair_material_id(a, mp_vm);
                if idx == 0 {
                    match cur_id {
                        None => {
                            let _ = a.invoke(mp_vm, "CreateNewSharedHairMaterial", &[]);
                        }
                        Some(ref existing) if per_hair_category && claimed_mats.contains(existing) => {
                            let _ = a.invoke(mp_vm, "DuplicateSharedHairMaterial", &[]);
                        }
                        Some(_) => {}
                    }
                    cat_mat_id = selected_shared_hair_material_id(a, mp_vm);
                    if cat_mat_id.is_none()
                        || (per_hair_category
                            && cat_mat_id
                                .as_ref()
                                .map(|id| claimed_mats.contains(id))
                                .unwrap_or(false))
                    {
                        let _ = a.invoke(mp_vm, "UpdateMaterialNodes", &[]);
                        if let Ok(mnodes) = a.get_obj(mp_vm, "MaterialNodes") {
                            for mn in a.enumerate(mnodes).unwrap_or_default().into_iter().rev() {
                                if let Ok(mp) = a.get_obj(mn, "MaterialPath") {
                                    if let Some(mid) =
                                        a.get_string(mp, "SharedHairMaterialId").ok().flatten()
                                    {
                                        if !mid.is_empty()
                                            && (!per_hair_category || !claimed_mats.contains(&mid))
                                        {
                                            let _ = a.invoke(
                                                mp_vm,
                                                "set_SelectedMaterial",
                                                &[mn as *mut c_void],
                                            );
                                            cat_mat_id = Some(mid);
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if let Some(ref mid) = cat_mat_id {
                        claimed_mats.insert(mid.clone());
                    }
                } else if cur_id.is_none() || (per_hair_category && cur_id != cat_mat_id) {
                    // Bind sibling root groups in the same hair category to cat_mat_id if available
                    let mut bound = false;
                    if let Some(ref target_mid) = cat_mat_id {
                        if let Ok(mnodes) = a.get_obj(mp_vm, "MaterialNodes") {
                            for mn in a.enumerate(mnodes).unwrap_or_default() {
                                if let Ok(mp) = a.get_obj(mn, "MaterialPath") {
                                    if a.get_string(mp, "SharedHairMaterialId")
                                        .ok()
                                        .flatten()
                                        .as_deref()
                                        == Some(target_mid.as_str())
                                    {
                                        if a.invoke(
                                            mp_vm,
                                            "set_SelectedMaterial",
                                            &[mn as *mut c_void],
                                        )
                                        .is_ok()
                                        {
                                            bound = true;
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if !bound && cur_id.is_none() {
                        let _ = a.invoke(mp_vm, "CreateNewSharedHairMaterial", &[]);
                    }
                }
            }
            if let Some(mid) = cat_mat_id {
                unlocked_hair_cats.push(json!({
                    "category": cat,
                    "material_id": mid,
                }));
            }
        }
        clear_hair_guides(a, m);

        // Initialize raster layers on every worn SharedHairMaterial
        if let Ok(active_model) = a.get_obj(m.context, "ActiveModel") {
            if let Ok(leaf_dict) = a.invoke(active_model, "GetActiveLeafTransferables", &[]) {
                if let Ok(leaf_keys) = a.get_obj(leaf_dict, "Keys") {
                    if let Ok(mat_ids_col) = a.invoke(
                        active_model,
                        "GetSharedHairMaterialIdsReferredByTransferables",
                        &[leaf_keys as *mut c_void],
                    ) {
                    if let (Ok(shm_cls), Ok(q_hm_cls), Ok(q_layers_cls), Ok(begin_hm_cls)) = (
                        a.find_class(
                            "VRoidCore",
                            "VRoidCore.Common.SpecificTypes.SharedHairMaterialPath",
                        ),
                        a.find_class(
                            "VRoidCore",
                            "VRoidCore.Editing.Query.AdvancedEdit.GetHairMaterialQuery",
                        ),
                        a.find_class(
                            "VRoidCore",
                            "VRoidCore.Editing.Query.GetEditableImageRasterLayersQuery",
                        ),
                        a.find_class(
                            "VRoidCore",
                            "VRoidCore.Editing.History.Command.AdvancedEdit.BeginHairMaterialAdvancedEditCommand",
                        ),
                    ) {
                        for mat_id_obj in a.enumerate(mat_ids_col).unwrap_or_default() {
                            let Some(mat_id) = a.read_string(mat_id_obj) else {
                                continue;
                            };
                            let Ok(mat_path) = a.alloc_object(shm_cls) else {
                                continue;
                            };
                            let s_mid = a.new_string(&mat_id);
                            if a.invoke(mat_path, ".ctor", &[s_mid as *mut c_void]).is_err() {
                                continue;
                            }
                            let cur_active = a.get_obj(m.context, "ActiveModel").unwrap_or(active_model);
                            // Check if already has raster layers
                            let mut has_layers = false;
                            if let Ok(q_hm) = a.alloc_object(q_hm_cls) {
                                if a.invoke(q_hm, ".ctor", &[mat_path as *mut c_void]).is_ok() {
                                    if let Ok(hm_res) =
                                        a.invoke(q_hm, "Execute", &[cur_active as *mut c_void])
                                    {
                                        if let Ok(secs) = a.get_field_ptr(hm_res, "sections") {
                                            for s in a.enumerate(secs).unwrap_or_default() {
                                                if a.obj_class_name(s) == "Texture" {
                                                    if let Ok(eip) =
                                                        a.get_field_ptr(s, "editableImagePath")
                                                    {
                                                        if !eip.is_null() {
                                                            if let Ok(ql) =
                                                                a.alloc_object(q_layers_cls)
                                                            {
                                                                if a.invoke(
                                                                    ql,
                                                                    ".ctor",
                                                                    &[eip as *mut c_void],
                                                                )
                                                                .is_ok()
                                                                {
                                                                    if let Ok(lp) = a.invoke(
                                                                        ql,
                                                                        "Execute",
                                                                        &[cur_active as *mut c_void],
                                                                    ) {
                                                                        if !a
                                                                            .enumerate(lp)
                                                                            .unwrap_or_default()
                                                                            .is_empty()
                                                                        {
                                                                            has_layers = true;
                                                                            break;
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if !has_layers {
                                if let Ok(cmd) = a.alloc_object(begin_hm_cls) {
                                    let s_def = a.new_string("Default");
                                    let mut apply_col: u8 = 1;
                                    if a.invoke(
                                        cmd,
                                        ".ctor",
                                        &[
                                            mat_path as *mut c_void,
                                            s_def as *mut c_void,
                                            &mut apply_col as *mut u8 as *mut c_void,
                                        ],
                                    )
                                    .is_ok()
                                    {
                                        let _ = a.invoke(
                                            m.context,
                                            "ExecuteSyncCommand",
                                            &[cmd as *mut c_void],
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
            }
        }
    }

    // Unlock Clothing & Accessory raster layers when requested.
    // Extract owned (gid, slot) pairs BEFORE any ExecuteSyncCommand so raw IL2CPP
    // pointers cannot be invalidated by GC compaction during model mutations.
    let active_model = a.get_obj(m.context, "ActiveModel")?;
    let groups_dict = a.invoke(active_model, "GetActiveTransferableGroups", &[])?;
    let group_vals = a.enumerate(a.get_obj(groups_dict, "Values")?)?;
    let mut candidate_groups: Vec<(String, String)> = Vec::new();
    for g in group_vals {
        if g.is_null() {
            continue;
        }
        let gid = a.get_string(g, "Id")?.unwrap_or_default();
        let gtype = a.get_string(g, "Type")?.unwrap_or_default();
        let slot = gtype.rsplit('.').next().unwrap_or(&gtype).to_string();
        if !gid.is_empty() {
            candidate_groups.push((gid, slot));
        }
    }
    let q_edited_cls = a
        .find_class(
            "VRoidCore",
            "VRoidCore.Editing.Query.GetIsTextureInTransferableGroupEditedQuery",
        )
        .ok();
    let begin_cloth_cls = a
        .find_class(
            "VRoidCore",
            "VRoidCore.Editing.History.Command.AdvancedEdit.BeginClothingAdvancedEditCommand",
        )
        .ok();
    let begin_acc_cls = a
        .find_class(
            "VRoidCore",
            "VRoidCore.Editing.History.Command.AdvancedEdit.BeginAccessoryAdvancedEditCommand",
        )
        .ok();

    for (gid, slot) in candidate_groups {
        let slot = slot.as_str();
        let slot_lower = slot.to_ascii_lowercase();

        let is_clothing_slot = matches!(
            slot,
            "Onepiece"
                | "Tops"
                | "Bottoms"
                | "InnerTop"
                | "InnerBottom"
                | "Socks"
                | "Shoes"
                | "NeckAccessory"
                | "ArmAccessory"
        );
        let is_acc_slot = slot.starts_with("Accessory") && !is_clothing_slot;
        if !is_clothing_slot && !is_acc_slot {
            continue;
        }

        let want_this = do_all
            || (sf == "clothing" || sf == "outfit") && is_clothing_slot
            || sf.starts_with("accessor") && is_acc_slot
            || slot_lower.contains(&sf);
        if !want_this {
            continue;
        }

        let cur_active = a.get_obj(m.context, "ActiveModel")?;
        let mut already_edited = false;
        if let Some(qe_cls) = q_edited_cls {
            if let Ok(qe) = a.alloc_object(qe_cls) {
                let s_gid = a.new_string(&gid);
                if a.invoke(qe, ".ctor", &[s_gid as *mut c_void]).is_ok() {
                    if let Ok(b_box) = a.invoke(qe, "Execute", &[cur_active as *mut c_void]) {
                        already_edited = a.unbox::<u8>(b_box).unwrap_or(0) != 0;
                    }
                }
            }
        }
        if already_edited {
            continue;
        }

        let leaf_dict_all = a.invoke(cur_active, "GetActiveLeafTransferables", &[])?;
        let vis_trans = a.get_obj(leaf_dict_all, "Keys")?;
        let s_gid = a.new_string(&gid);
        let s_def = a.new_string("Default");
        if is_clothing_slot {
            if let Some(bc_cls) = begin_cloth_cls {
                if let Ok(cmd) = a.alloc_object(bc_cls) {
                    if a.invoke(
                        cmd,
                        ".ctor",
                        &[
                            vis_trans as *mut c_void,
                            s_gid as *mut c_void,
                            s_def as *mut c_void,
                        ],
                    )
                    .is_ok()
                        && a.invoke(m.context, "ExecuteSyncCommand", &[cmd as *mut c_void])
                            .is_ok()
                    {
                        unlocked_groups.push(slot.to_string());
                    }
                }
            }
        } else if is_acc_slot {
            if let Some(ba_cls) = begin_acc_cls {
                if let Ok(cmd) = a.alloc_object(ba_cls) {
                    let mut apply_col: u8 = 1;
                    if a.invoke(
                        cmd,
                        ".ctor",
                        &[
                            vis_trans as *mut c_void,
                            s_gid as *mut c_void,
                            s_def as *mut c_void,
                            &mut apply_col as *mut u8 as *mut c_void,
                        ],
                    )
                    .is_ok()
                        && a.invoke(m.context, "ExecuteSyncCommand", &[cmd as *mut c_void])
                            .is_ok()
                    {
                        unlocked_groups.push(slot.to_string());
                    }
                }
            }
        }
    }

    Ok(json!({
        "ok": true,
        "unlocked_hair_categories": unlocked_hair_cats,
        "unlocked_part_slots": unlocked_groups,
        "model_token": m.token,
    }))
}

pub fn unlock_textures(params: &Value) -> Result<Value> {
    let slot_filter = params
        .get("slot")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let per_hair_category = params
        .get("per_hair_category")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let expected = check_expected_token(params).map(|s| s.to_string());

    let res = crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        unlock_textures_in_model(a, &m, slot_filter.as_deref(), per_hair_category)
    })?;
    wait_until_settled(3, Duration::from_secs(20))?;
    Ok(res)
}

pub fn list_textures(params: &Value) -> Result<Value> {
    let slot_filter = params
        .get("slot")
        .or_else(|| params.get("search"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_ascii_lowercase());
    let auto_unlock = params
        .get("unlock")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let per_hair_category = params
        .get("per_hair_category")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let expected = check_expected_token(params).map(|s| s.to_string());

    let out = crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        if auto_unlock {
            unlock_textures_in_model(a, &m, slot_filter.as_deref(), per_hair_category)?;
        }
        let active_model = a.get_obj(m.context, "ActiveModel")?;
        let leaf_dict = a.invoke(active_model, "GetActiveLeafTransferables", &[])?;
        let infos = a.enumerate(a.get_obj(leaf_dict, "Values")?)?;

        let q_img_cls = a.find_class(
            "VRoidCore",
            "VRoidCore.Editing.Query.GetEditableImagePathsForTransferableQuery",
        )?;
        let q_layers_cls = a.find_class(
            "VRoidCore",
            "VRoidCore.Editing.Query.GetEditableImageRasterLayersQuery",
        )?;
        let q_param_cls = a.find_class(
            "VRoidCore",
            "VRoidCore.Editing.Query.GetEditableImageLayerTreeParameterSetQuery",
        )?;

        let mut images_out = Vec::new();

        for info in infos {
            if info.is_null() {
                continue;
            }
            let tid = a.get_string(info, "Id")?.unwrap_or_default();
            let ttype = a.get_string(info, "Type")?.unwrap_or_default();
            let gtype = a.get_string(info, "GroupType")?.unwrap_or_default();
            let slot = gtype.rsplit('.').next().unwrap_or(&gtype).to_string();

            if let Some(ref sf) = slot_filter {
                let hay = format!("{slot} {ttype} {tid}").to_ascii_lowercase();
                if !hay.contains(sf) && sf != "all" && sf != "clothing" && sf != "outfit" {
                    continue;
                }
            }

            let q_img = a.alloc_object(q_img_cls)?;
            let s_tid = a.new_string(&tid);
            a.invoke(q_img, ".ctor", &[s_tid as *mut c_void])?;
            let img_paths_col =
                a.invoke(q_img, "Execute", &[active_model as *mut c_void])?;

            for img_path in a.enumerate(img_paths_col)? {
                if img_path.is_null() {
                    continue;
                }
                let image_id = a.get_string(img_path, "ImageId")?.unwrap_or_default();
                let q_layers = a.alloc_object(q_layers_cls)?;
                a.invoke(q_layers, ".ctor", &[img_path as *mut c_void])?;
                let layer_paths_col =
                    a.invoke(q_layers, "Execute", &[active_model as *mut c_void])?;

                let mut layers_json = Vec::new();
                for lpath in a.enumerate(layer_paths_col)? {
                    if lpath.is_null() {
                        continue;
                    }
                    let node_id = a.get_string(lpath, "NodeId")?.unwrap_or_default();
                    let q_ps = a.alloc_object(q_param_cls)?;
                    a.invoke(q_ps, ".ctor", &[lpath as *mut c_void])?;
                    let ps = a.invoke(q_ps, "Execute", &[active_model as *mut c_void])?;
                    let name = a.get_string(ps, "Name")?.unwrap_or_default();
                    let opacity = (a.get_f32(ps, "Opacity").unwrap_or(1.0) * 1000.0).round() / 1000.0;
                    let visible = a.get_bool(ps, "Visibility").unwrap_or(true);
                    layers_json.push(json!({
                        "node_id": node_id,
                        "name": name,
                        "visible": visible,
                        "opacity": opacity,
                    }));
                }

                images_out.push(json!({
                    "slot": slot,
                    "transferable_type": ttype.rsplit('.').next().unwrap_or(&ttype),
                    "transferable_id": tid,
                    "image_id": image_id,
                    "layer_count": layers_json.len(),
                    "layers": layers_json,
                }));
            }
        }

        // Also expose SharedHairMaterial editable textures (with hair category ownership mapping!)
        let want_hair = slot_filter
            .as_ref()
            .map(|sf| {
                sf == "all"
                    || "hairmaterial".contains(sf.as_str())
                    || sf.contains("hair")
                    || normalize_hair_cat(sf).is_ok()
            })
            .unwrap_or(true);
        if want_hair {
            let mat_to_cats = map_hair_material_categories(a, &m);
            let cur_active_root = a.get_obj(m.context, "ActiveModel").unwrap_or(active_model);
            if let Ok(leaf_d) = a.invoke(cur_active_root, "GetActiveLeafTransferables", &[]) {
                if let Ok(vis_trans) = a.get_obj(leaf_d, "Keys") {
                if let Ok(mat_ids_col) = a.invoke(
                    cur_active_root,
                    "GetSharedHairMaterialIdsReferredByTransferables",
                    &[vis_trans as *mut c_void],
                ) {
                    if let (Ok(shm_path_cls), Ok(q_hm_cls), Ok(begin_hm_cls)) = (
                        a.find_class(
                            "VRoidCore",
                            "VRoidCore.Common.SpecificTypes.SharedHairMaterialPath",
                        ),
                        a.find_class(
                            "VRoidCore",
                            "VRoidCore.Editing.Query.AdvancedEdit.GetHairMaterialQuery",
                        ),
                        a.find_class(
                            "VRoidCore",
                            "VRoidCore.Editing.History.Command.AdvancedEdit.BeginHairMaterialAdvancedEditCommand",
                        ),
                    ) {
                        for mat_id_obj in a.enumerate(mat_ids_col).unwrap_or_default() {
                            let Some(mat_id) = a.read_string(mat_id_obj) else {
                                continue;
                            };
                            let used_cats = mat_to_cats.get(&mat_id).cloned().unwrap_or_default();
                            if let Some(ref sf) = slot_filter {
                                if let Ok(exact_cat) = normalize_hair_cat(sf) {
                                    if !used_cats.is_empty()
                                        && !used_cats.iter().any(|c| c == exact_cat)
                                    {
                                        continue;
                                    }
                                }
                            }

                            let Ok(mat_path) = a.alloc_object(shm_path_cls) else {
                                continue;
                            };
                            let s_mid = a.new_string(&mat_id);
                            if a.invoke(mat_path, ".ctor", &[s_mid as *mut c_void]).is_err() {
                                continue;
                            }

                            let collect_hm_tex = |active_mdl: *mut Il2CppObject| -> Vec<(*mut Il2CppObject, String)> {
                                let mut found = Vec::new();
                                let Ok(q_hm) = a.alloc_object(q_hm_cls) else { return found };
                                if a.invoke(q_hm, ".ctor", &[mat_path as *mut c_void]).is_err() {
                                    return found;
                                }
                                let Ok(hm_res) = a.invoke(q_hm, "Execute", &[active_mdl as *mut c_void]) else {
                                    return found;
                                };
                                fn walk_sec(
                                    a: &Il2CppApi,
                                    sec: *mut Il2CppObject,
                                    out: &mut Vec<(*mut Il2CppObject, String)>,
                                ) {
                                    if sec.is_null() {
                                        return;
                                    }
                                    let cname = a.obj_class_name(sec);
                                    if cname == "Texture" {
                                        if let Ok(eip) = a.get_field_ptr(sec, "editableImagePath") {
                                            if !eip.is_null() {
                                                let tkey = a
                                                    .get_field_ptr(sec, "translationKey")
                                                    .ok()
                                                    .and_then(|s| a.read_string(s))
                                                    .unwrap_or_default();
                                                out.push((eip, tkey));
                                            }
                                        }
                                    } else if let Ok(children) = a.get_field_ptr(sec, "childSections") {
                                        for c in a.enumerate(children).unwrap_or_default() {
                                            walk_sec(a, c, out);
                                        }
                                    }
                                }
                                if let Ok(secs) = a.get_field_ptr(hm_res, "sections") {
                                    for s in a.enumerate(secs).unwrap_or_default() {
                                        walk_sec(a, s, &mut found);
                                    }
                                }
                                found
                            };

                            let mut hm_textures = collect_hm_tex(cur_active_root);
                            let mut has_any_layers = false;
                            for (eip, _) in &hm_textures {
                                if let Ok(ql) = a.alloc_object(q_layers_cls) {
                                    if a.invoke(ql, ".ctor", &[*eip as *mut c_void]).is_ok() {
                                        if let Ok(lp_col) = a.invoke(ql, "Execute", &[cur_active_root as *mut c_void]) {
                                            if !a.enumerate(lp_col).unwrap_or_default().is_empty() {
                                                has_any_layers = true;
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                            if !has_any_layers && (slot_filter.is_some() || auto_unlock) {
                                if let Ok(cmd) = a.alloc_object(begin_hm_cls) {
                                    let s_def = a.new_string("Default");
                                    let mut apply_col: u8 = 1;
                                    if a.invoke(
                                        cmd,
                                        ".ctor",
                                        &[
                                            mat_path as *mut c_void,
                                            s_def as *mut c_void,
                                            &mut apply_col as *mut u8 as *mut c_void,
                                        ],
                                    )
                                    .is_ok()
                                    {
                                        let _ = a.invoke(m.context, "ExecuteSyncCommand", &[cmd as *mut c_void]);
                                        if let Ok(new_active) = a.get_obj(m.context, "ActiveModel") {
                                            hm_textures = collect_hm_tex(new_active);
                                        }
                                    }
                                }
                            }

                            let cur_active = a.get_obj(m.context, "ActiveModel").unwrap_or(cur_active_root);
                            for (eip, tkey) in hm_textures {
                                let image_id = a.get_string(eip, "ImageId")?.unwrap_or_default();
                                let Ok(q_layers) = a.alloc_object(q_layers_cls) else { continue };
                                if a.invoke(q_layers, ".ctor", &[eip as *mut c_void]).is_err() {
                                    continue;
                                }
                                let Ok(layer_paths_col) =
                                    a.invoke(q_layers, "Execute", &[cur_active as *mut c_void])
                                else {
                                    continue;
                                };
                                let mut layers_json = Vec::new();
                                for lpath in a.enumerate(layer_paths_col).unwrap_or_default() {
                                    if lpath.is_null() {
                                        continue;
                                    }
                                    let node_id = a.get_string(lpath, "NodeId")?.unwrap_or_default();
                                    let q_ps = a.alloc_object(q_param_cls)?;
                                    a.invoke(q_ps, ".ctor", &[lpath as *mut c_void])?;
                                    let ps = a.invoke(q_ps, "Execute", &[cur_active as *mut c_void])?;
                                    let name = a.get_string(ps, "Name")?.unwrap_or_default();
                                    let opacity =
                                        (a.get_f32(ps, "Opacity").unwrap_or(1.0) * 1000.0).round() / 1000.0;
                                    let visible = a.get_bool(ps, "Visibility").unwrap_or(true);
                                    layers_json.push(json!({
                                        "node_id": node_id,
                                        "name": name,
                                        "visible": visible,
                                        "opacity": opacity,
                                    }));
                                }
                                images_out.push(json!({
                                    "slot": "HairMaterial",
                                    "material_id": mat_id,
                                    "used_by_categories": used_cats,
                                    "transferable_type": tkey.rsplit('.').next().unwrap_or(&tkey),
                                    "transferable_id": "__base__",
                                    "image_id": image_id,
                                    "layer_count": layers_json.len(),
                                    "layers": layers_json,
                                }));
                            }
                        }
                    }
                }
                }
            }
        }

        let mut resp = json!({
            "model_token": m.token,
            "count": images_out.len(),
            "textures": images_out,
        });
        if images_out.is_empty() && !auto_unlock {
            resp["hint"] = json!("Pass unlock=true (or CLI `--unlock` / `vrm-ctl unlock-textures`) to initialize editable raster layers on stock Hair, Clothing, or Accessory presets.");
        }
        Ok(resp)
    })?;
    if auto_unlock {
        wait_until_settled(2, Duration::from_secs(15))
            .map_err(|e| anyhow!("TEXTURE_UNLOCK_SETTLE_FAILED: {e}"))?;
    }
    Ok(out)
}

pub fn export_texture(params: &Value) -> Result<Value> {
    let tid = params
        .get("transferable_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Missing 'transferable_id' (call list_textures first)"))?;
    let image_id = params
        .get("image_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Missing 'image_id'"))?;
    let node_id = params.get("node_id").and_then(|v| v.as_str());
    let out_path_str = params
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Missing output PNG 'path'"))?;

    let mut out_path = Path::new(out_path_str).to_path_buf();
    if out_path.extension().is_none() {
        out_path.set_extension("png");
    }
    if out_path.is_relative() {
        out_path = std::env::current_dir()?.join(out_path);
    }
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    let expected = check_expected_token(params).map(|s| s.to_string());

    crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        let active_model = a.get_obj(m.context, "ActiveModel")?;
        let img_path = make_editable_image_path(a, active_model, tid, image_id)?;

        let chosen_node_id = if let Some(nid) = node_id {
            nid.to_string()
        } else {
            let q_layers_cls = a.find_class(
                "VRoidCore",
                "VRoidCore.Editing.Query.GetEditableImageRasterLayersQuery",
            )?;
            let q_layers = a.alloc_object(q_layers_cls)?;
            a.invoke(q_layers, ".ctor", &[img_path as *mut c_void])?;
            let layers = a.enumerate(a.invoke(
                q_layers,
                "Execute",
                &[active_model as *mut c_void],
            )?)?;
            let first = layers
                .first()
                .copied()
                .ok_or_else(|| anyhow!("No raster layers found in {tid} / {image_id}"))?;
            a.get_string(first, "NodeId")?
                .ok_or_else(|| anyhow!("Layer NodeId is null"))?
        };

        let layer_path_cls = a.find_class(
            "VRoidCore",
            "VRoidCore.Common.SpecificTypes.EditableImageRasterLayerPath",
        )?;
        let layer_path = a.alloc_object(layer_path_cls)?;
        let s_nid = a.new_string(&chosen_node_id);
        a.invoke(
            layer_path,
            ".ctor",
            &[img_path as *mut c_void, s_nid as *mut c_void],
        )?;

        let q_content_cls = a.find_class(
            "VRoidCore",
            "VRoidCore.Editing.Query.GetRasterLayerContentQuery",
        )?;
        let q_content = a.alloc_object(q_content_cls)?;
        a.invoke(q_content, ".ctor", &[layer_path as *mut c_void])?;
        let content_res =
            a.invoke(q_content, "Execute", &[active_model as *mut c_void])?;
        if content_res.is_null() {
            bail!("GetRasterLayerContentQuery returned null");
        }

        let bsize = a.get_field_val::<BitmapSize>(content_res, "size")?;
        let width = bsize.x;
        let height = bsize.y;
        if width <= 0 || height <= 0 {
            bail!("Invalid raster layer dimensions {}x{}", width, height);
        }

        let rgba_arr_ptr = a.get_field_ptr(content_res, "rgbaBytes")?;
        let raw_rgba = if rgba_arr_ptr.is_null() {
            vec![0u8; (width * height * 4) as usize]
        } else {
            let cls = unsafe { (a.object_get_class)(rgba_arr_ptr) };
            if unsafe { (a.class_get_rank)(cls) } > 0 {
                a.read_byte_array(rgba_arr_ptr)?
            } else if a.try_find_field(cls, "array").is_some() {
                let inner = a.get_field_ptr(rgba_arr_ptr, "array")?;
                a.read_byte_array(inner)?
            } else {
                a.read_byte_array(rgba_arr_ptr)?
            }
        };

        let row_stride = (width as usize) * 4;
        let h_u = height as usize;
        let mut top_down = vec![0u8; row_stride * h_u];
        if raw_rgba.len() >= row_stride * h_u {
            for y in 0..h_u {
                let src = (h_u - 1 - y) * row_stride;
                let dst = y * row_stride;
                top_down[dst..dst + row_stride].copy_from_slice(&raw_rgba[src..src + row_stride]);
            }
        }

        let mut png_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png_bytes, width as u32, height as u32);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header()?;
            writer.write_image_data(&top_down)?;
        }
        std::fs::write(&out_path, &png_bytes)?;

        Ok(json!({
            "ok": true,
            "path": out_path.to_string_lossy(),
            "width": width,
            "height": height,
            "bytes": png_bytes.len(),
            "transferable_id": tid,
            "image_id": image_id,
            "node_id": chosen_node_id,
            "model_token": m.token,
        }))
    })
}

pub fn import_texture(params: &Value) -> Result<Value> {
    let tid = params
        .get("transferable_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Missing 'transferable_id' (call list_textures first)"))?
        .to_string();
    let image_id = params
        .get("image_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Missing 'image_id'"))?
        .to_string();
    let node_id = params
        .get("node_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let in_path_str = params
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Missing input PNG 'path'"))?;
    let png_bytes = std::fs::read(in_path_str)
        .map_err(|e| anyhow!("Failed to read PNG '{}': {e}", in_path_str))?;
    let expected = check_expected_token(params).map(|s| s.to_string());

    let res = crate::run_on_main_thread(|a| {
        let m = resolve_live_model(a, expected.as_deref())?;
        ensure_edit_screen(a, &m)?;

        let tex_cls = a.find_class("UnityEngine.CoreModule", "UnityEngine.Texture2D")?;
        let tex = a.alloc_object(tex_cls)?;
        let mut w_init: i32 = 2;
        let mut h_init: i32 = 2;
        let ctor2 = a.find_method_by_param_types(tex_cls, ".ctor", &["System.Int32", "System.Int32"])?;
        a.invoke_raw(
            ctor2,
            tex as *mut c_void,
            &[
                &mut w_init as *mut i32 as *mut c_void,
                &mut h_init as *mut i32 as *mut c_void,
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
        let byte_arr = a.new_byte_array(&png_bytes)?;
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
            bail!("ImageConversion.LoadImage failed to decode '{}'", in_path_str);
        }

        let width = a.get_i32(tex, "width")?;
        let height = a.get_i32(tex, "height")?;
        let get_px = a.find_method(tex_cls, "GetPixels", 0)?;
        let pixels_arr = a.invoke_raw(get_px, tex as *mut c_void, &[]);
        let _ = a.invoke_raw(destroy_m, ptr::null_mut(), &[tex as *mut c_void]);
        let pixels_arr = pixels_arr?;

        let active_model = a.get_obj(m.context, "ActiveModel")?;
        let img_path = make_editable_image_path(a, active_model, &tid, &image_id)?;

        let mut bsize = BitmapSize { x: width, y: height };

        let mode = if let Some(ref nid) = node_id {
            let layer_path_cls = a.find_class(
                "VRoidCore",
                "VRoidCore.Common.SpecificTypes.EditableImageRasterLayerPath",
            )?;
            let layer_path = a.alloc_object(layer_path_cls)?;
            let s_nid = a.new_string(nid);
            a.invoke(
                layer_path,
                ".ctor",
                &[img_path as *mut c_void, s_nid as *mut c_void],
            )?;
            let cmd_cls = a.find_class(
                "VRoidCore",
                "VRoidCore.Editing.History.Command.LoadImageToEditableImageRasterLayerCommand",
            )?;
            let cmd = a.alloc_object(cmd_cls)?;
            a.invoke(
                cmd,
                ".ctor",
                &[
                    layer_path as *mut c_void,
                    &mut bsize as *mut BitmapSize as *mut c_void,
                    pixels_arr as *mut c_void,
                ],
            )?;
            a.invoke(m.context, "ExecuteSyncCommand", &[cmd as *mut c_void])?;
            "replace_layer"
        } else {
            let cmd_cls = a.find_class(
                "VRoidCore",
                "VRoidCore.Editing.History.Command.LoadImageAsNewRasterLayerCommand",
            )?;
            let cmd = a.alloc_object(cmd_cls)?;
            a.invoke(
                cmd,
                ".ctor",
                &[
                    img_path as *mut c_void,
                    &mut bsize as *mut BitmapSize as *mut c_void,
                    pixels_arr as *mut c_void,
                ],
            )?;
            a.invoke(m.context, "ExecuteSyncCommand", &[cmd as *mut c_void])?;
            "new_layer"
        };

        Ok(json!({
            "ok": true,
            "mode": mode,
            "width": width,
            "height": height,
            "transferable_id": tid,
            "image_id": image_id,
            "node_id": node_id,
            "model_token": m.token,
        }))
    })?;

    wait_until_settled(3, Duration::from_secs(20))?;
    Ok(res)
}
