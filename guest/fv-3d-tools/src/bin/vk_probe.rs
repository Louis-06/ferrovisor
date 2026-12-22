//! Sonde Vulkan (phase 7a, portée en Rust à l'étape 19j) : charge un ICD Vulkan Windows (par défaut
//! `vulkan_virtio.dll`, Venus), crée une instance, liste les GPU et leurs propriétés, crée un
//! périphérique et une file, puis dessine un triangle vert hors écran et relit les pixels.
//! Aucun chargeur Vulkan requis : les fonctions viennent de l'interface ICD
//! (`vk_icdGetInstanceProcAddr`), la crate `ash` ne sert qu'aux types et aux appels.
//! Même sortie et mêmes codes de retour que l'ancienne sonde en C.
//! Usage : `vk_probe.exe [chemin de l'ICD]`.

#[cfg(windows)]
fn main() {
    std::process::exit(imp::run());
}

#[cfg(not(windows))]
fn main() {
    eprintln!("vk_probe ne fonctionne que sous Windows");
    std::process::exit(1);
}

#[cfg(windows)]
mod imp {
    use ash::vk;
    use ash::{Device, Entry, Instance, StaticFn};
    use fv_3d_tools::shaders::{TRI_FRAG, TRI_VERT};
    use windows::core::PCSTR;
    use windows::Win32::Foundation::GetLastError;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};

    const W: u32 = 64;
    const H: u32 = 64;

    fn find_mem(
        mp: &vk::PhysicalDeviceMemoryProperties,
        bits: u32,
        want: vk::MemoryPropertyFlags,
    ) -> u32 {
        for i in 0..mp.memory_type_count {
            if bits & (1 << i) != 0 && mp.memory_types[i as usize].property_flags.contains(want) {
                return i;
            }
        }
        u32::MAX
    }

    /// Affiche « <appel> = <code> » comme l'ancienne sonde et renvoie l'erreur.
    fn echec(nom: &str, e: vk::Result) -> i32 {
        println!("  {nom} = {}", e.as_raw());
        1
    }

    fn nom_c(b: &[std::ffi::c_char]) -> String {
        let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
        String::from_utf8_lossy(&b.iter().take(n).map(|&c| c as u8).collect::<Vec<_>>())
            .into_owned()
    }

    /// Rendu hors écran d'un triangle vert (64x64, RGBA8) sur fond noir, relecture des pixels.
    fn render_triangle(inst: &Instance, pd: vk::PhysicalDevice, dev: &Device) -> i32 {
        // SAFETY : tous les appels Vulkan reçoivent des structures valides et des objets créés ici.
        unsafe {
            let mp = inst.get_physical_device_memory_properties(pd);
            let q = dev.get_device_queue(0, 0);
            let ii = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(vk::Format::R8G8B8A8_UNORM)
                .extent(vk::Extent3D {
                    width: W,
                    height: H,
                    depth: 1,
                })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED);
            let img = match dev.create_image(&ii, None) {
                Ok(i) => i,
                Err(e) => return echec("vkCreateImage", e),
            };
            let mr = dev.get_image_memory_requirements(img);
            let mut t = find_mem(
                &mp,
                mr.memory_type_bits,
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
            );
            if t == u32::MAX {
                t = find_mem(&mp, mr.memory_type_bits, vk::MemoryPropertyFlags::empty());
            }
            let ai = vk::MemoryAllocateInfo::default()
                .allocation_size(mr.size)
                .memory_type_index(t);
            let im = match dev.allocate_memory(&ai, None) {
                Ok(m) => m,
                Err(e) => return echec("vkAllocateMemory(image)", e),
            };
            if let Err(e) = dev.bind_image_memory(img, im, 0) {
                return echec("vkBindImageMemory", e);
            }
            let vi = vk::ImageViewCreateInfo::default()
                .image(img)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(vk::Format::R8G8B8A8_UNORM)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                });
            let view = match dev.create_image_view(&vi, None) {
                Ok(v) => v,
                Err(e) => return echec("vkCreateImageView", e),
            };
            let bi = vk::BufferCreateInfo::default()
                .size(u64::from(W * H * 4))
                .usage(vk::BufferUsageFlags::TRANSFER_DST)
                .sharing_mode(vk::SharingMode::EXCLUSIVE);
            let buf = match dev.create_buffer(&bi, None) {
                Ok(b) => b,
                Err(e) => return echec("vkCreateBuffer", e),
            };
            let mr = dev.get_buffer_memory_requirements(buf);
            let visible = vk::MemoryPropertyFlags::HOST_VISIBLE;
            let mut t = find_mem(
                &mp,
                mr.memory_type_bits,
                visible | vk::MemoryPropertyFlags::HOST_COHERENT,
            );
            if t == u32::MAX {
                t = find_mem(&mp, mr.memory_type_bits, visible);
            }
            let ai = vk::MemoryAllocateInfo::default()
                .allocation_size(mr.size)
                .memory_type_index(t);
            let bm = match dev.allocate_memory(&ai, None) {
                Ok(m) => m,
                Err(e) => return echec("vkAllocateMemory(buffer)", e),
            };
            if let Err(e) = dev.bind_buffer_memory(buf, bm, 0) {
                return echec("vkBindBufferMemory", e);
            }
            let ad = [vk::AttachmentDescription::default()
                .format(vk::Format::R8G8B8A8_UNORM)
                .samples(vk::SampleCountFlags::TYPE_1)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(vk::AttachmentStoreOp::STORE)
                .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
                .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
                .initial_layout(vk::ImageLayout::UNDEFINED)
                .final_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)];
            let ar = [vk::AttachmentReference {
                attachment: 0,
                layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            }];
            let sp = [vk::SubpassDescription::default()
                .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
                .color_attachments(&ar)];
            let rpi = vk::RenderPassCreateInfo::default()
                .attachments(&ad)
                .subpasses(&sp);
            let rp = match dev.create_render_pass(&rpi, None) {
                Ok(r) => r,
                Err(e) => return echec("vkCreateRenderPass", e),
            };
            let vues = [view];
            let fi = vk::FramebufferCreateInfo::default()
                .render_pass(rp)
                .attachments(&vues)
                .width(W)
                .height(H)
                .layers(1);
            let fb = match dev.create_framebuffer(&fi, None) {
                Ok(f) => f,
                Err(e) => return echec("vkCreateFramebuffer", e),
            };
            let smv = vk::ShaderModuleCreateInfo::default().code(&TRI_VERT);
            let smf = vk::ShaderModuleCreateInfo::default().code(&TRI_FRAG);
            let mv = match dev.create_shader_module(&smv, None) {
                Ok(m) => m,
                Err(e) => return echec("vkCreateShaderModule", e),
            };
            let mf = match dev.create_shader_module(&smf, None) {
                Ok(m) => m,
                Err(e) => return echec("vkCreateShaderModule", e),
            };
            let pli = vk::PipelineLayoutCreateInfo::default();
            let pl = match dev.create_pipeline_layout(&pli, None) {
                Ok(p) => p,
                Err(e) => return echec("vkCreatePipelineLayout", e),
            };
            let main = c"main";
            let st = [
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::VERTEX)
                    .module(mv)
                    .name(main),
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::FRAGMENT)
                    .module(mf)
                    .name(main),
            ];
            let vis = vk::PipelineVertexInputStateCreateInfo::default();
            let ias = vk::PipelineInputAssemblyStateCreateInfo::default()
                .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
            let vp = [vk::Viewport {
                x: 0.0,
                y: 0.0,
                width: W as f32,
                height: H as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            }];
            let sc = [vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent: vk::Extent2D {
                    width: W,
                    height: H,
                },
            }];
            let vps = vk::PipelineViewportStateCreateInfo::default()
                .viewports(&vp)
                .scissors(&sc);
            let rs = vk::PipelineRasterizationStateCreateInfo::default()
                .polygon_mode(vk::PolygonMode::FILL)
                .cull_mode(vk::CullModeFlags::NONE)
                .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
                .line_width(1.0);
            let ms = vk::PipelineMultisampleStateCreateInfo::default()
                .rasterization_samples(vk::SampleCountFlags::TYPE_1);
            let cba = [vk::PipelineColorBlendAttachmentState::default()
                .color_write_mask(vk::ColorComponentFlags::from_raw(0xF))];
            let cbs = vk::PipelineColorBlendStateCreateInfo::default().attachments(&cba);
            let gpi = [vk::GraphicsPipelineCreateInfo::default()
                .stages(&st)
                .vertex_input_state(&vis)
                .input_assembly_state(&ias)
                .viewport_state(&vps)
                .rasterization_state(&rs)
                .multisample_state(&ms)
                .color_blend_state(&cbs)
                .layout(pl)
                .render_pass(rp)];
            let pipe = match dev.create_graphics_pipelines(vk::PipelineCache::null(), &gpi, None) {
                Ok(p) => p[0],
                Err((_, e)) => return echec("vkCreateGraphicsPipelines", e),
            };
            let cpi = vk::CommandPoolCreateInfo::default();
            let pool = match dev.create_command_pool(&cpi, None) {
                Ok(p) => p,
                Err(e) => return echec("vkCreateCommandPool", e),
            };
            let cai = vk::CommandBufferAllocateInfo::default()
                .command_pool(pool)
                .level(vk::CommandBufferLevel::PRIMARY)
                .command_buffer_count(1);
            let cb = match dev.allocate_command_buffers(&cai) {
                Ok(c) => c[0],
                Err(e) => return echec("vkAllocateCommandBuffers", e),
            };
            let cbi = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            if let Err(e) = dev.begin_command_buffer(cb, &cbi) {
                return echec("vkBeginCommandBuffer", e);
            }
            let cv = [vk::ClearValue {
                color: vk::ClearColorValue {
                    float32: [0.0, 0.0, 0.0, 1.0],
                },
            }];
            let rbi = vk::RenderPassBeginInfo::default()
                .render_pass(rp)
                .framebuffer(fb)
                .render_area(sc[0])
                .clear_values(&cv);
            dev.cmd_begin_render_pass(cb, &rbi, vk::SubpassContents::INLINE);
            dev.cmd_bind_pipeline(cb, vk::PipelineBindPoint::GRAPHICS, pipe);
            dev.cmd_draw(cb, 3, 1, 0, 0);
            dev.cmd_end_render_pass(cb);
            let bc = [vk::BufferImageCopy {
                buffer_offset: 0,
                buffer_row_length: 0,
                buffer_image_height: 0,
                image_subresource: vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                },
                image_offset: vk::Offset3D { x: 0, y: 0, z: 0 },
                image_extent: vk::Extent3D {
                    width: W,
                    height: H,
                    depth: 1,
                },
            }];
            dev.cmd_copy_image_to_buffer(cb, img, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, buf, &bc);
            if let Err(e) = dev.end_command_buffer(cb) {
                return echec("vkEndCommandBuffer", e);
            }
            let cbs = [cb];
            let si = [vk::SubmitInfo::default().command_buffers(&cbs)];
            if let Err(e) = dev.queue_submit(q, &si, vk::Fence::null()) {
                return echec("vkQueueSubmit", e);
            }
            if let Err(e) = dev.queue_wait_idle(q) {
                return echec("vkQueueWaitIdle", e);
            }
            let mrg = [vk::MappedMemoryRange::default()
                .memory(bm)
                .offset(0)
                .size(vk::WHOLE_SIZE)];
            let px = match dev.map_memory(bm, 0, u64::from(W * H * 4), vk::MemoryMapFlags::empty())
            {
                Ok(p) if !p.is_null() => p as *const u8,
                Ok(_) => return echec("vkMapMemory", vk::Result::SUCCESS),
                Err(e) => return echec("vkMapMemory", e),
            };
            let _ = dev.invalidate_mapped_memory_ranges(&mrg);
            let px = std::slice::from_raw_parts(px, (W * H * 4) as usize);
            let (mut vert, mut noir, mut autre) = (0, 0, 0);
            for p in px.chunks_exact(4) {
                if p[0] == 0 && p[1] == 255 && p[2] == 0 {
                    vert += 1;
                } else if p[0] == 0 && p[1] == 0 && p[2] == 0 {
                    noir += 1;
                } else {
                    autre += 1;
                }
            }
            let c = &px[(((H / 2) * W + W / 2) * 4) as usize..][..4];
            let k = &px[..4];
            println!(
                "  rendu triangle {W}x{H} : pixel centre ({},{},{},{}), coin ({},{},{},{}) ; verts {vert}, noirs {noir}, autres {autre}",
                c[0], c[1], c[2], c[3], k[0], k[1], k[2], k[3]
            );
            let ok = c[1] == 255 && c[0] == 0 && k[1] == 0 && vert > 500 && noir > 500;
            println!(
                "  RESULTAT TRIANGLE : {}",
                if ok {
                    "OK (rendu GPU hote, relecture conforme)"
                } else {
                    "ECHEC"
                }
            );
            i32::from(!ok)
        }
    }

    pub fn run() -> i32 {
        let chemin = std::env::args()
            .nth(1)
            .unwrap_or_else(|| "vulkan_virtio.dll".to_string());
        let Ok(c) = std::ffi::CString::new(chemin.clone()) else {
            return 2;
        };
        // SAFETY : chaîne C terminée par NUL ; l'ICD reste chargé jusqu'à la fin du programme.
        let h = match unsafe { LoadLibraryA(PCSTR(c.as_ptr().cast())) } {
            Ok(h) => h,
            Err(_) => {
                println!("LoadLibrary({chemin}) a échoué : {}", unsafe {
                    GetLastError().0
                });
                return 2;
            }
        };
        // SAFETY : nom terminé par NUL.
        let Some(gipa) =
            (unsafe { GetProcAddress(h, PCSTR(c"vk_icdGetInstanceProcAddr".as_ptr().cast())) })
        else {
            println!("vk_icdGetInstanceProcAddr absent");
            return 2;
        };
        // SAFETY : l'ICD exporte `vk_icdGetInstanceProcAddr` avec la signature de
        // `vkGetInstanceProcAddr`.
        let gipa: vk::PFN_vkGetInstanceProcAddr = unsafe { std::mem::transmute(gipa) };
        // SAFETY : `gipa` est valide tant que l'ICD est chargé.
        let entry = unsafe {
            Entry::from_static_fn(StaticFn {
                get_instance_proc_addr: gipa,
            })
        };
        let app = vk::ApplicationInfo::default()
            .application_name(c"fv-vk-probe")
            .application_version(1)
            .engine_name(c"none")
            .engine_version(1)
            .api_version(vk::API_VERSION_1_1);
        let ici = vk::InstanceCreateInfo::default().application_info(&app);
        // SAFETY : structures valides.
        let inst = match unsafe { entry.create_instance(&ici, None) } {
            Ok(i) => {
                println!("vkCreateInstance = 0");
                i
            }
            Err(e) => {
                println!("vkCreateInstance = {}", e.as_raw());
                return 1;
            }
        };
        let mut rc = 0;
        // SAFETY : instance valide ; les périphériques physiques en dépendent.
        unsafe {
            let pds = match inst.enumerate_physical_devices() {
                Ok(p) => p,
                Err(e) => {
                    println!("vkEnumeratePhysicalDevices = {}, 0 GPU", e.as_raw());
                    return 1;
                }
            };
            println!("vkEnumeratePhysicalDevices = 0, {} GPU", pds.len());
            if pds.is_empty() {
                return 1;
            }
            for (i, &pd) in pds.iter().enumerate() {
                let p = inst.get_physical_device_properties(pd);
                println!(
                    "GPU {i} : {} | type {} | API {}.{}.{} | pilote 0x{:x} | vendeur 0x{:x} | périph 0x{:x}",
                    nom_c(&p.device_name),
                    p.device_type.as_raw(),
                    vk::api_version_major(p.api_version),
                    vk::api_version_minor(p.api_version),
                    vk::api_version_patch(p.api_version),
                    p.driver_version,
                    p.vendor_id,
                    p.device_id
                );
                println!(
                    "  maxImageDimension2D={} maxComputeWorkGroupInvocations={} maxBoundDescriptorSets={}",
                    p.limits.max_image_dimension2_d,
                    p.limits.max_compute_work_group_invocations,
                    p.limits.max_bound_descriptor_sets
                );
                let mp = inst.get_physical_device_memory_properties(pd);
                let nb_tas = mp.memory_heap_count as usize;
                for (k, tas) in mp.memory_heaps.iter().take(nb_tas).enumerate() {
                    println!(
                        "  tas {k} : {} Mio (drapeaux {})",
                        tas.size >> 20,
                        tas.flags.as_raw()
                    );
                }
                let qf = inst.get_physical_device_queue_family_properties(pd);
                for (k, f) in qf.iter().enumerate() {
                    println!(
                        "  famille de files {k} : drapeaux 0x{:x}, {} files",
                        f.queue_flags.as_raw(),
                        f.queue_count
                    );
                }
                let prio = [1.0f32];
                let qci = [vk::DeviceQueueCreateInfo::default()
                    .queue_family_index(0)
                    .queue_priorities(&prio)];
                let dci = vk::DeviceCreateInfo::default().queue_create_infos(&qci);
                match inst.create_device(pd, &dci, None) {
                    Ok(dev) => {
                        println!("  vkCreateDevice = 0");
                        rc |= render_triangle(&inst, pd, &dev);
                    }
                    Err(e) => println!("  vkCreateDevice = {}", e.as_raw()),
                }
            }
        }
        rc
    }
}
