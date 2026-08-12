use std::collections::HashSet;

use proc_macro2::{Literal, Span, TokenStream};
use quote::quote;
use syn::Ident;

use crate::{Demangle, WgslTypeMap, TypePath, WriteOptions};

pub fn structs(
    module: &naga::Module,
    options: WriteOptions<impl WgslTypeMap>,
    layouter: &naga::proc::Layouter,
    demangler: impl Demangle,
) -> Vec<(TypePath, TokenStream)> {
    let mut global_variable_types = HashSet::new();
    for g in module.global_variables.iter() {
        add_types_recursive(&mut global_variable_types, module, g.1.ty);
    }

    // Create matching Rust structs for WGSL structs.
    // This is a UniqueArena, so each struct will only be generated once.
    module
        .types
        .iter()
        .filter(|(h, _)| {
            // Check if the struct will need to be used by the user from Rust.
            // This includes function inputs like vertex attributes and global variables.
            // Shader stage function outputs will not be accessible from Rust.
            // Skipping internal structs helps avoid issues deriving encase or bytemuck.
            !module
                .entry_points
                .iter()
                .any(|e| e.function.result.as_ref().map(|r| r.ty) == Some(*h))
                && module
                    .entry_points
                    .iter()
                    .any(|e| e.function.arguments.iter().any(|a| a.ty == *h))
                || global_variable_types.contains(h)
        })
        .filter_map(|(t_handle, t)| {
            if let naga::TypeInner::Struct { members, .. } = &t.inner {
                let path = demangler.demangle(t.name.as_ref()?);
                let s = rust_struct(
                    &path,
                    members,
                    layouter,
                    t_handle,
                    module,
                    options,
                    &global_variable_types,
                    demangler.clone(),
                );
                Some((path, s))
            } else {
                None
            }
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn rust_struct(
    path: &TypePath,
    members: &[naga::StructMember],
    layouter: &naga::proc::Layouter,
    t_handle: naga::Handle<naga::Type>,
    module: &naga::Module,
    options: WriteOptions<impl WgslTypeMap>,
    global_variable_types: &HashSet<naga::Handle<naga::Type>>,
    demangler: impl Demangle,
) -> TokenStream {
    let name = &path.name;
    let struct_name = Ident::new(name, Span::call_site());
    let is_unsized = struct_has_rts_array_member(&members, module);
    
    // This includes storage, uniform, and workgroup variables.
    // This also means types that are never used will not be validated.
    // Structs used only for vertex inputs do not require validation on desktop platforms.
    // Vertex input layout is handled already by setting the attribute offsets and types.
    // This allows vertex input field types without padding like vec3 for positions.
    // TODO: Vertex inputs and buffers have different padding requirements. This must be addressed.
    // TODO: Can internal memory representation of same structure change depending on which context it is used in? Does WGSL allow this?
    let is_host_shareable = global_variable_types.contains(&t_handle);
    let is_vertex_input = is_vertex_stage_argument(module, t_handle);
    
    let derive_bytemuck = !is_unsized && (is_host_shareable || (is_vertex_input && options.derive_bytemuck_vertex));
    
    // Skip builtins since they don't require user specified data.
    let members: Vec<_> = members
        .iter()
        .filter(|m| !matches!(m.binding, Some(naga::Binding::BuiltIn(_))))
        .cloned()
        .collect();
    
    let layout = layouter[t_handle];
    
    // TODO: Does the Rust alignment matter if it's copied to a buffer anyway?
    let struct_size = Literal::usize_unsuffixed(layout.size as usize);
    let assert_size_text = format!("size of {name} does not match WGSL");
    
    // Assert that the Rust layout matches the WGSL layout.
    // Vertex structs have their layout manually specified and don't need validation.
    let assert_layout = is_host_shareable.then(|| {
        let assert_size = (!is_unsized).then_some(quote! {
            const _: () = assert!(std::mem::size_of::<#struct_name>() == #struct_size, #assert_size_text);
        });
        
        let assert_member_offsets: Vec<_> = members
            .iter()
            .map(|m| {
                let field_name = Ident::new(m.name.as_ref().unwrap(), Span::call_site());
                let rust_offset = quote!(std::mem::offset_of!(#struct_name, #field_name));
                
                let wgsl_offset = Literal::usize_unsuffixed(m.offset as usize);
                
                let assert_text = format!(
                    "offset of {}.{} does not match WGSL",
                    name,
                    m.name.as_ref().unwrap()
                );
                quote! {
                    const _: () = assert!(#rust_offset == #wgsl_offset, #assert_text);
                }
            })
            .collect();
        
        quote! {
            #assert_size
            #(#assert_member_offsets)*
        }
    });

    let members = struct_members(path, &members, module, &layout, layouter, is_host_shareable, options, demangler);
    let mut derives = Vec::new();

    derives.push(quote!(Debug));
    derives.push(quote!(PartialEq));
    
    if !is_unsized {
        derives.push(quote!(Copy));
        derives.push(quote!(Clone));
    }
    
    if derive_bytemuck {
        derives.push(quote!(bytemuck::Pod));
        derives.push(quote!(bytemuck::Zeroable));
    }

    if options.derive_serde {
        derives.push(quote!(serde::Serialize));
        derives.push(quote!(serde::Deserialize));
    }

    quote! {
        #[repr(C)]
        #[derive(#(#derives),*)]
        pub struct #struct_name {
            #(#members),*
        }
        #assert_layout
    }
}

fn is_vertex_stage_argument(module: &naga::Module, t_handle: naga::Handle<naga::Type>) -> bool {
    module
        .entry_points
        .iter()
        .filter(|entry| entry.stage == naga::ShaderStage::Vertex)
        .flat_map(|entry| entry.function.arguments.iter())
        .any(|arg| arg.ty == t_handle)
}

fn add_types_recursive(
    types: &mut HashSet<naga::Handle<naga::Type>>,
    module: &naga::Module,
    ty: naga::Handle<naga::Type>,
) {
    types.insert(ty);

    match &module.types[ty].inner {
        naga::TypeInner::Pointer { base, .. } => add_types_recursive(types, module, *base),
        naga::TypeInner::Array { base, .. } => add_types_recursive(types, module, *base),
        naga::TypeInner::Struct { members, .. } => {
            for member in members {
                add_types_recursive(types, module, member.ty);
            }
        }
        naga::TypeInner::BindingArray { base, .. } => add_types_recursive(types, module, *base),
        _ => (),
    }
}

fn struct_members(
    path: &TypePath,
    members: &[naga::StructMember],
    module: &naga::Module,
    struct_layout: &naga::proc::TypeLayout,
    layouter: &naga::proc::Layouter,
    padding: bool,
    options: WriteOptions<impl WgslTypeMap>,
    demangler: impl Demangle,
) -> Vec<TokenStream> {
    let mut result = Vec::with_capacity(members.len());
    let mut last_offset = 0;
    let mut pad_count = 0;
    let mut runtime_sized = false;
    
    let mut add_padding = |result: &mut Vec<TokenStream>, size: usize| {
        let padding_name = Ident::new(&format!("_pad_{pad_count}"), Span::call_site());
        let padding_size = Literal::usize_unsuffixed(size);
        pad_count += 1;
        
        let serde_attr = options.derive_serde.then_some(quote!( #[serde(skip)] ));
        
        result.push(quote!(#serde_attr pub #padding_name: [u8; #padding_size]));
    };
    
    for (index, member) in members.iter().enumerate() {
        let member_name = Ident::new(member.name.as_ref().unwrap(), Span::call_site());
        let ty = &module.types[member.ty];
        let layout = layouter[member.ty];
        
        if padding {
            match member.offset.checked_sub(last_offset) {
                None => panic!("Member {member_name} overlaps with the previous member"),
                Some(0) => {},
                Some(padding) => add_padding(&mut result, padding as usize),
            }
        }
        
        last_offset = member.offset + layout.size;
        
        match ty.inner {
            naga::TypeInner::Array {
                base,
                size: naga::ArraySize::Dynamic,
                stride: _,
            } => {
                if index != members.len() - 1 {
                    panic!("Only the last field of a struct can be a runtime-sized array");
                }
                
                let element_type = options.type_map.map_type(
                    path,
                    module,
                    &module.types[base],
                    demangler.clone(),
                );
                
                runtime_sized = true;
                result.push(quote!(pub #member_name: [#element_type]));
            },
            naga::TypeInner::Matrix { // Expand 3-row matrices to 4-row in order to remove internal padding
                scalar,
                columns,
                rows: naga::VectorSize::Tri,
            } => {
                let member_type = options.type_map.map_type(
                    path,
                    module,
                    &naga::Type {
                        inner: naga::TypeInner::Matrix { columns, scalar, rows: naga::VectorSize::Quad },
                        name: ty.name.clone(),
                    },
                    demangler.clone(),
                );
                result.push(quote!(pub #member_name: #member_type));
            }
            _ => {
                if options.derive_serde && array_too_long_for_serde(ty, module) {
                    panic!("Can't derive serde traits on an array larger than 32 elements");
                    // TODO: Find workaround
                }
                
                let member_type = options.type_map.map_type(
                    path,
                    module,
                    ty,
                    demangler.clone(),
                );
                result.push(quote!(pub #member_name: #member_type));
            }
        }
    }
    
    if padding && !runtime_sized {
        match struct_layout.size.checked_sub(last_offset) {
            None => panic!("Struct members overflowed past the struct end"),
            Some(0) => {},
            Some(padding) => add_padding(&mut result, padding as usize),
        }
    }
    
    result
}

fn struct_has_rts_array_member(members: &[naga::StructMember], module: &naga::Module) -> bool {
    members.iter().any(|m| {
        matches!(
            module.types[m.ty].inner,
            naga::TypeInner::Array {
                size: naga::ArraySize::Dynamic,
                ..
            }
        )
    })
}

fn array_too_long_for_serde(ty: &naga::Type, module: &naga::Module) -> bool {
    match ty.inner {
        naga::TypeInner::Array { size: naga::ArraySize::Constant(size), .. } if size.get() > 32 => true,
        naga::TypeInner::Array { size: naga::ArraySize::Dynamic, .. } => true,
        naga::TypeInner::Array { base, .. } => array_too_long_for_serde(&module.types[base], module),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::{
        ModulePath, WriteOptions, assert_rust_snapshot, assert_tokens_eq,
        create_shader_module,
    };
    use indoc::indoc;
    use crate::wgsl::{GlamWgslTypeMap, NalgebraWgslTypeMap};
    
    fn struct_tokens(module: &naga::Module, options: WriteOptions<impl WgslTypeMap>) -> TokenStream {
        let mut layouter = naga::proc::Layouter::default();
        layouter.update(module.to_ctx()).unwrap();

        let structs = structs(module, options, &layouter, |s: &str| TypePath {
            parent: ModulePath::default(),
            name: s.to_string(),
        });
        let structs = structs.iter().map(|(_, s)| s);
        quote!(#(#structs)*)
    }

    #[test]
    fn write_all_structs_rust() {
        let output = create_shader_module(
            include_str!("../tests/shaders/struct/types.wgsl"),
            "shader.wgsl",
            WriteOptions::default_rust(),
        )
        .unwrap();
        assert_rust_snapshot!(output);
    }

    #[test]
    fn write_all_structs_glam() {
        let output = create_shader_module(
            include_str!("../tests/shaders/struct/types.wgsl"),
            "shader.wgsl",
            WriteOptions {
                type_map: GlamWgslTypeMap,
                ..WriteOptions::default()
            },
        )
        .unwrap();
        assert_rust_snapshot!(output);
    }

    #[test]
    fn write_all_structs_nalgebra() {
        let output = create_shader_module(
            include_str!("../tests/shaders/struct/types.wgsl"),
            "shader.wgsl",
            WriteOptions {
                type_map: NalgebraWgslTypeMap,
                ..WriteOptions::default()
            },
        )
        .unwrap();
        assert_rust_snapshot!(output);
    }

    #[test]
    fn write_all_structs_serde() {
        let output = create_shader_module(
            include_str!("../tests/shaders/struct/types.wgsl"),
            "shader.wgsl",
            WriteOptions {
                derive_serde: true,
                rustfmt: true,
                ..WriteOptions::default_rust()
            },
        )
        .unwrap();
        assert_rust_snapshot!(output);
    }

    #[test]
    fn write_all_structs_skip_stage_outputs() {
        let source = indoc! {r#"
            struct Input0 {
                a: u32,
                b: i32,
                c: f32,
                d: f64,
            };

            struct Output0 {
                a: f32
            }

            struct Unused {
                a: vec3<f32>
            }

            @fragment
            fn main(in: Input0) -> Output0 {
                var out: Output0;
                return out;
            }
        "#};

        let module = naga::front::wgsl::parse_str(source).unwrap();

        let actual = struct_tokens(
            &module,
            WriteOptions {
                rustfmt: true,
                ..WriteOptions::default_rust()
            },
        );

        assert_tokens_eq!(
            quote! {
                #[repr(C)]
                #[derive(Debug, PartialEq, Copy, Clone)]
                pub struct Input0 {
                    pub a: u32,
                    pub b: i32,
                    pub c: f32,
                    pub d: f64,
                }
            },
            actual
        );
    }

    #[test]
    fn write_all_structs_bytemuck_skip_input_layout_validation() {
        // Structs used only for vertex inputs don't require layout validation.
        // Correctly specifying the offsets is handled by the buffer layout itself.
        let source = indoc! {r#"
            struct Input0 {
                a: u32,
                b: i32,
                c: f32,
            };

            @vertex
            fn main(input: Input0) -> vec4<f32> {
                return vec4(0.0);
            }
        "#};

        let module = naga::front::wgsl::parse_str(source).unwrap();

        let actual = struct_tokens(
            &module,
            WriteOptions {
                derive_serde: false,
                rustfmt: true,
                ..WriteOptions::default_rust()
            },
        );

        assert_tokens_eq!(
            quote! {
                #[repr(C)]
                #[derive(Debug, PartialEq, Copy, Clone)]
                pub struct Input0 {
                    pub a: u32,
                    pub b: i32,
                    pub c: f32,
                }
            },
            actual
        );
    }

    #[test]
    fn write_all_structs_bytemuck_f64_vec() {
        // Structs used only for vertex inputs don't require layout validation.
        // Correctly specifying the offsets is handled by the buffer layout itself.
        let source = indoc! {r#"
            struct Input0 {
                a: u32,
                b: i32,
                c: f64,
            };

            @vertex
            fn main(input: Input0) -> vec4<f64> {
                return vec4(0.0);
            }
        "#};

        let module = naga::front::wgsl::parse_str(source).unwrap();

        let actual = struct_tokens(
            &module,
            WriteOptions {
                derive_serde: false,
                rustfmt: true,
                ..WriteOptions::default_rust()
            },
        );

        assert_tokens_eq!(
            quote! {
                #[repr(C)]
                #[derive(Debug, PartialEq, Copy, Clone)]
                pub struct Input0 {
                    pub a: u32,
                    pub b: i32,
                    pub c: f64,
                }
            },
            actual
        );
    }

    #[test]
    fn write_all_structs_bytemuck_input_layout_validation() {
        // The struct is also used with a storage buffer and should be validated.
        let output = create_shader_module(
            include_str!("../tests/shaders/struct/bytemuck_input_layout_validation.wgsl"),
            "bytemuck_input_layout_validation.wgsl",
            WriteOptions {
                derive_bytemuck_vertex: true,
                derive_serde: false,
                rustfmt: true,
                ..WriteOptions::default_rust()
            },
        )
        .unwrap();
        assert_rust_snapshot!(output);
    }
    
    #[test]
    fn write_padding() {
        let source = indoc! {r#"
            struct Padded {
                a: f32,
                b: vec3f,
                c: vec2i,
                d: vec4u,
                e: i32,
            };

            @group(0) @binding(0)
            var <storage, read_write> rts: Padded;
        "#};
        let module = naga::front::wgsl::parse_str(source).unwrap();
        
        let actual = struct_tokens(&module, WriteOptions::default_rust());
        
        assert_tokens_eq!(
            quote! {
                #[repr(C)]
                #[derive(Debug, PartialEq, Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
                pub struct Padded {
                    pub a: f32,
                    pub _pad_0: [u8; 12],
                    pub b: [f32; 3],
                    pub _pad_1: [u8; 4],
                    pub c: [i32; 2],
                    pub _pad_2: [u8; 8],
                    pub d: [u32; 4],
                    pub e: i32,
                    pub _pad_3: [u8; 12],
                }
                const _: () = assert!(
                    std::mem::size_of::<Padded>() == 80,
                    "size of Padded does not match WGSL"
                );
                const _: () = assert!(
                    std::mem::offset_of!(Padded, a) == 0,
                    "offset of Padded.a does not match WGSL"
                );
                const _: () = assert!(
                    std::mem::offset_of!(Padded, b) == 16,
                    "offset of Padded.b does not match WGSL"
                );
                const _: () = assert!(
                    std::mem::offset_of!(Padded, c) == 32,
                    "offset of Padded.c does not match WGSL"
                );
                const _: () = assert!(
                    std::mem::offset_of!(Padded, d) == 48,
                    "offset of Padded.d does not match WGSL"
                );
                const _: () = assert!(
                    std::mem::offset_of!(Padded, e) == 64,
                    "offset of Padded.e does not match WGSL"
                );
            },
            actual
        );
    }

    #[test]
    fn write_runtime_sized_array_vertex() {
        let source = indoc! {r#"
            struct RtsStruct {
                other_data: i32,
                the_array: array<u32>,
            };

            @vertex
            fn main(in: RtsStruct) ->  @location(0) vec4<f32> {
                return vec4(0.0);
            }
        "#};
        let module = naga::front::wgsl::parse_str(source).unwrap();

        let actual = struct_tokens(&module, WriteOptions::default_rust());
        
        assert_tokens_eq!(
            quote! {
                #[repr(C)]
                #[derive(Debug, PartialEq)]
                pub struct RtsStruct {
                    pub other_data: i32,
                    pub the_array: [u32],
                }
            },
            actual
        );
    }
    
    #[test]
    fn write_runtime_sized_array_host_shareable() {
        let source = indoc! {r#"
            struct RtsStruct {
                other_data: i32,
                the_array: array<u32>,
            };

            @group(0) @binding(0)
            var <storage, read_write> rts:RtsStruct;
        "#};
        let module = naga::front::wgsl::parse_str(source).unwrap();
        
        let actual = struct_tokens(&module, WriteOptions::default_rust());
        
        assert_tokens_eq!(
            quote! {
                #[repr(C)]
                #[derive(Debug, PartialEq)]
                pub struct RtsStruct {
                    pub other_data: i32,
                    pub the_array: [u32],
                }
                const _: () = assert!(
                    std::mem::offset_of!(RtsStruct, other_data) == 0,
                    "offset of RtsStruct.other_data does not match WGSL"
                );
                const _: () = assert!(
                    std::mem::offset_of!(RtsStruct, the_array) == 4,
                    "offset of RtsStruct.the_array does not match WGSL"
                );
            },
            actual
        );
    }

    #[test]
    #[should_panic]
    fn write_runtime_sized_array_not_last_field() {
        let source = indoc! {r#"
            struct RtsStruct {
                other_data: i32,
                the_array: array<u32>,
                more_data: i32,
            };

            @group(0) @binding(0)
            var <storage, read_write> rts:RtsStruct;
        "#};
        let module = naga::front::wgsl::parse_str(source).unwrap();
        
        let _ = struct_tokens(&module, WriteOptions::default_rust());
    }
}
