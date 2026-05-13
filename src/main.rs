slint::include_modules!();

use rfd::FileDialog;
use slint::Model;
use std::rc::Rc;
use std::process::Command;
use nalgebra::{Rotation3, Point3};

// Using your custom dart_io crate
use dart_io::File as DartFile;

fn main() {
    let desktop = DesktopWindow::new().unwrap();
    let ui_handle = desktop.as_weak();

    desktop.on_selectFiles({
        let ui_handle = ui_handle.clone();
        move || {
            let ui = ui_handle.unwrap();
            if let Some(paths) = FileDialog::new().add_filter("GLB", &["glb"]).pick_files() {
                let slint_files: Vec<File> = paths
                    .into_iter()
                    .map(|p| File { path: p.to_string_lossy().to_string().into() })
                    .collect();
                ui.set_selectedFiles(rc_vec_to_model(slint_files));
            }
        }
    });

    desktop.on_selectOutput({
        let ui_handle = ui_handle.clone();
        move |x_str, y_str, z_str, _comp_str| {
            let ui = ui_handle.unwrap();
            
            let x_rad = x_str.parse::<f32>().unwrap_or(0.0).to_radians();
            let y_rad = y_str.parse::<f32>().unwrap_or(0.0).to_radians();
            let z_rad = z_str.parse::<f32>().unwrap_or(0.0).to_radians();
            let rotation = Rotation3::from_euler_angles(x_rad, y_rad, z_rad);
            
            let file_paths: Vec<String> = ui.get_selectedFiles().iter()
                .map(|f| f.path.to_string()).collect();
            
            let ui_weak = ui_handle.clone();

            std::thread::spawn(move || {
                if let Some(output_folder) = FileDialog::new().pick_folder() {
                    for path_str in file_paths {
                        let input_path = std::path::Path::new(&path_str);
                        let stem = input_path.file_stem().unwrap().to_string_lossy();
                        
                        let rotated_path = output_folder.join(format!("{}_rotated.glb", stem));
                        let compressed_path = output_folder.join(format!("{}_compressed.glb", stem));

                        // 1. Bake rotation into GLB (Rust side)
                        if let Ok(_) = bake_and_save_glb(input_path, &rotated_path, rotation) {
                            
                            // 2. gltf-transform handles optimization
                            let comp_val = if _comp_str.is_empty() { 
                                "7".to_string() 
                            } else { 
                                _comp_str.to_string() 
                            };
                            /*
                            let status = Command::new("gltf-transform")
                                .arg("optimize")
                                .arg(rotated_path.to_str().unwrap())
                                .arg(compressed_path.to_str().unwrap())
                                .arg("--compress".to_string())
                                .arg("draco".to_string())
                                .status();

                            if let Ok(s) = status {
                                if s.success() {
                                    // 3. Delete intermediate using dart_io
                                    let temp_file = DartFile { 
                                        full_path: rotated_path.to_string_lossy().to_string() 
                                    };
                                    temp_file.delete_sync();
                                }
                            }
                            */
                        }
                    }
                }

                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_processing(false);
                    }
                });
            });
        }
    });

    desktop.run().unwrap()
}

fn bake_and_save_glb(
    input: &std::path::Path, 
    output: &std::path::Path, 
    rotation: Rotation3<f32>
) -> Result<(), Box<dyn std::error::Error>> {

    let (doc, buffers, _) = gltf::import(input)?;
    let mut new_buffers = buffers.clone();

    for mesh in doc.meshes() {
        for primitive in mesh.primitives() {
            let reader = primitive.reader(|buffer| Some(&buffers[buffer.index()]));
            
            if let Some(pos_iter) = reader.read_positions() {
                if let Some(accessor) = primitive.get(&gltf::Semantic::Positions) {
                    let view = accessor.view().unwrap();
                    let buffer_idx = view.buffer().index();
                    let view_offset = view.offset();
                    let acc_offset = accessor.offset();
                    let stride = view.stride().unwrap_or(12);

                    let mut current_offset = view_offset + acc_offset;
                    for pos in pos_iter {
                        let rotated = rotation * Point3::new(pos[0], pos[1], pos[2]);
                        
                        let buf = &mut new_buffers[buffer_idx].0;
                        buf[current_offset..current_offset+4].copy_from_slice(&rotated.x.to_le_bytes());
                        buf[current_offset+4..current_offset+8].copy_from_slice(&rotated.y.to_le_bytes());
                        buf[current_offset+8..current_offset+12].copy_from_slice(&rotated.z.to_le_bytes());
                        
                        current_offset += stride;
                    }
                }
            }
        }
    }

    let json_root = doc.into_json();
    let mut json_bytes = serde_json::to_vec(&json_root)?;

    // JSON Chunk must be 4-byte aligned (padded with spaces)
    while json_bytes.len() % 4 != 0 {
        json_bytes.push(0x20); 
    }

    // Binary Chunk must be 4-byte aligned (padded with nulls)
    let mut bin_bytes = if !new_buffers.is_empty() {
        new_buffers[0].0.clone()
    } else {
        Vec::new()
    };

    while bin_bytes.len() % 4 != 0 {
        bin_bytes.push(0x00);
    }

    // Compute GLB lengths
    let json_len = json_bytes.len() as u32;
    let bin_len = bin_bytes.len() as u32;
    let total_length = 12 + (8 + json_len) + (if bin_len > 0 { 8 + bin_len } else { 0 });

    let mut file_bytes = Vec::with_capacity(total_length as usize);

    // 1. Header (12 bytes)
    file_bytes.extend_from_slice(b"glTF");
    file_bytes.extend_from_slice(&2u32.to_le_bytes());
    file_bytes.extend_from_slice(&total_length.to_le_bytes());

    // 2. JSON Chunk (8 bytes header + data)
    file_bytes.extend_from_slice(&json_len.to_le_bytes());
    file_bytes.extend_from_slice(b"JSON");
    file_bytes.extend_from_slice(&json_bytes);

    // 3. BIN Chunk (8 bytes header + data)
    if bin_len > 0 {
        file_bytes.extend_from_slice(&bin_len.to_le_bytes());
        file_bytes.extend_from_slice(b"BIN\x00"); // Ensure 4-byte "BIN " type
        file_bytes.extend_from_slice(&bin_bytes);
    }

    // Write using dart_io
    let output_file = DartFile { 
        full_path: output.to_string_lossy().to_string() 
    };
    output_file.write_as_bytes(file_bytes);

    Ok(())
}

fn rc_vec_to_model<T: Clone + 'static>(v: Vec<T>) -> slint::ModelRc<T> {
    slint::ModelRc::from(Rc::new(slint::VecModel::from(v)))
}