use std::collections::HashSet;

use proc_macro2::{Literal, Span, TokenStream};
use quote::quote;
use syn::Ident;

use crate::{Demangle, WgslTypeMap, TypePath, WriteOptions, ModulePath};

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
    
    let mut has_rts_structs = false;

    // Create matching Rust structs for WGSL structs.
    // This is a UniqueArena, so each struct will only be generated once.
    let mut structs: Vec<_> = module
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
                
                if members.iter().any(|m| matches!(module.types[m.ty].inner, naga::TypeInner::Array { size: naga::ArraySize::Dynamic, .. })) {
                    has_rts_structs = true;
                }
                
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
        .collect();
    
    if has_rts_structs {
        let shared_path = TypePath {
            parent: ModulePath::default(),
            name: "__SHARED_RTS".to_string(),
        };
        
        structs.push((shared_path, rts_traits_shared()))
    }
    
    structs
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
    let rts_desc = get_rts_desc(path, &struct_name, &members, module, options, demangler.clone());
    
    // This includes storage, uniform, and workgroup variables.
    // This also means types that are never used will not be validated.
    // Structs used only for vertex inputs do not require validation on desktop platforms.
    // Vertex input layout is handled already by setting the attribute offsets and types.
    // This allows vertex input field types without padding like vec3 for positions.
    // TODO: Vertex inputs and buffers have different padding requirements. This must be addressed.
    // TODO: Can internal memory representation of same structure change depending on which context it is used in? Does WGSL allow this?
    let is_host_shareable = global_variable_types.contains(&t_handle);
    let is_vertex_input = is_vertex_stage_argument(module, t_handle);
    
    let derive_bytemuck = rts_desc.is_none() && (is_host_shareable || (is_vertex_input && options.derive_bytemuck_vertex));
    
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
        let assert_size = rts_desc.is_none().then_some(quote! {
            const _: () = assert!(std::mem::size_of::<#struct_name>() == #struct_size, #assert_size_text);
        });
        
        let concrete_type = if let Some(rts_desc) = &rts_desc {
            let sized_alias_name = &rts_desc.sized_alias_name;
            quote! { #sized_alias_name<1> }
        } else {
            quote! { #struct_name }
        };
        
        let assert_member_offsets: Vec<_> = members
            .iter()
            .map(|m| {
                let field_name = Ident::new(m.name.as_ref().unwrap(), Span::call_site());
                let rust_offset = quote!(std::mem::offset_of!(#concrete_type, #field_name));
                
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

    let member_fields = struct_members(path, &members, module, &layout, layouter, is_host_shareable, options, demangler.clone());
    let mut derives = Vec::new();

    derives.push(quote!(Debug));
    derives.push(quote!(PartialEq));
    derives.push(quote!(Copy));
    derives.push(quote!(Clone));
    
    if derive_bytemuck {
        derives.push(quote!(bytemuck::Pod));
        derives.push(quote!(bytemuck::Zeroable));
    }

    if options.derive_serde {
        derives.push(quote!(serde::Serialize));
        derives.push(quote!(serde::Deserialize));
    }
    
    let (generics, unsized_helpers) = rts_desc.as_ref().map(|rts_desc| {
        let element_type = &rts_desc.element_type;
        let init_trait = path.parent.relative_path(&TypePath {
            parent: ModulePath::default(),
            name: "RtsArrayInit".to_string(),
        });
        let generics = quote!(<Tail: #init_trait<#element_type> + ?Sized = [#element_type]>);
        let unsized_helpers = unsized_helpers(path, &struct_name, &members, rts_desc, module, options, demangler.clone());
        
        (generics, unsized_helpers)
    }).unzip();

    quote! {
        #[repr(C)]
        #[derive(#(#derives),*)]
        pub struct #struct_name #generics {
            #(#member_fields),*
        }
        #unsized_helpers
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
    let mut is_unsized = false;
    
    let mut add_padding = |result: &mut Vec<TokenStream>, size: usize| {
        let padding_name = Ident::new(&format!("_pad_{pad_count}"), Span::call_site());
        let padding_size = Literal::usize_unsuffixed(size);
        pad_count += 1;
        
        let serde_attr = options.derive_serde.then_some(quote!( #[serde(skip)] ));
        
        result.push(quote!(#serde_attr pub #padding_name: [u8; #padding_size]));
    };
    
    for (index, member) in members.iter().enumerate() {
        let member_name = Ident::new(member.name.as_ref().unwrap(), Span::call_site());
        let layout = layouter[member.ty];
        
        if padding {
            match member.offset.checked_sub(last_offset) {
                None => panic!("Member {member_name} overlaps with the previous member"),
                Some(0) => {},
                Some(padding) => add_padding(&mut result, padding as usize),
            }
        }
        
        last_offset = member.offset + layout.size;
        
        let member_type = match struct_member_type(path, member, module, options, demangler.clone()) {
            Some(member_type) => member_type,
            None => {
                if index != members.len() - 1 {
                    panic!("Only the last field of a struct can be a runtime-sized array");
                }
                
                is_unsized = true;
                quote!(Tail)
            },
        };
        
        result.push(quote!(pub #member_name: #member_type));
    }
    
    if padding && !is_unsized {
        match struct_layout.size.checked_sub(last_offset) {
            None => panic!("Struct members overflowed past the struct end"),
            Some(0) => {},
            Some(padding) => add_padding(&mut result, padding as usize),
        }
    }
    
    result
}

fn struct_member_type(
    path: &TypePath,
    member: &naga::StructMember,
    module: &naga::Module,
    options: WriteOptions<impl WgslTypeMap>,
    demangler: impl Demangle,
) -> Option<TokenStream> {
    let ty = &module.types[member.ty];
    
    match ty.inner {
        naga::TypeInner::Array {
            size: naga::ArraySize::Dynamic,
            ..
        } => None,
        naga::TypeInner::Matrix { // Expand 3-row matrices to 4-row in order to remove internal padding
            scalar,
            columns,
            rows: naga::VectorSize::Tri,
            ..
        } => {
            Some(options.type_map.map_type(
                path,
                module,
                &naga::Type {
                    inner: naga::TypeInner::Matrix { columns, scalar, rows: naga::VectorSize::Quad },
                    name: ty.name.clone(),
                },
                demangler.clone(),
            ))
        }
        _ => {
            if options.derive_serde && array_too_long_for_serde(ty, module) {
                panic!("Can't derive serde traits on an array larger than 32 elements");
                // TODO: Find workaround
            }
            
            Some(options.type_map.map_type(
                path,
                module,
                ty,
                demangler.clone(),
            ))
        }
    }
}

fn unsized_helpers(
    path: &TypePath,
    struct_name: &Ident,
    members: &[naga::StructMember],
    rts_desc: &RtsDesc,
    module: &naga::Module,
    options: WriteOptions<impl WgslTypeMap>,
    demangler: impl Demangle,
) -> TokenStream {
    let RtsDesc {
        sized_alias_name,
        element_type: rts_element_type,
        member: rts_member,
    } = rts_desc;
    let rts_member_name = Ident::new(rts_member.name.as_ref().unwrap(), Span::call_site());
    let init_trait = path.parent.relative_path(&TypePath {
        parent: ModulePath::default(),
        name: "RtsArrayInit".to_string(),
    });
    let array_trait = path.parent.relative_path(&TypePath {
        parent: ModulePath::default(),
        name: "RtsArrayInit".to_string(),
    });
    
    let members =
        members
            .iter()
            .flat_map(|member| {
                let member_name = Ident::new(member.name.as_ref().unwrap(), Span::call_site());
                let member_type = struct_member_type(path, member, module, options, demangler.clone())?;
                Some((member_name, member_type))
            });
    
    let members_assigns = members.clone().map(|(member_name, _)| quote!((&raw mut (*this).#member_name).write(value.#member_name);));
    
    quote!(
        pub type #sized_alias_name<const N: usize> = #struct_name<[#rts_element_type; N]>;
        
        unsafe impl<const N: usize> bytemuck::Zeroable for #sized_alias_name<N> {}
        unsafe impl<const N: usize> bytemuck::Pod for #sized_alias_name<N> {}
        
        impl<T: #init_trait<#rts_element_type>> From<#struct_name<T>> for Box<#struct_name> {
            fn from(value: #struct_name<T>) -> Box<#struct_name> {
                use std::{ptr, alloc};
                unsafe {
                    let #rts_member_name = value.#rts_member_name.as_slice();
                    let header_size = size_of::<#sized_alias_name<0>>();
                    let tail_item_size = size_of::<#rts_element_type>();
                    assert!(#rts_member_name.len().saturating_mul(tail_item_size).saturating_add(header_size) < isize::MAX as usize);
                    
                    let metadata: <#struct_name as ptr::Pointee>::Metadata = ptr::metadata(#rts_member_name);
                    let ptr: *const #struct_name = ptr::from_raw_parts(ptr::null::<()>(), metadata);
                    let layout = alloc::Layout::for_value_raw(ptr);
                    let this = alloc::alloc(layout);
                    if this.is_null() {
                        alloc::handle_alloc_error(layout);
                    }
                    
                    let this: *mut #struct_name = ptr::from_raw_parts_mut(this, metadata);
                    
                    #(#members_assigns);*
                    ptr::copy_nonoverlapping(#rts_member_name.as_ptr(), (&raw mut (*this).#rts_member_name) as *mut #rts_element_type, #rts_member_name.len());
                    
                    Box::from_raw(this)
                }
            }
        }
        
        impl<T> #struct_name<T>
        where T: #array_trait<u32> + ?Sized {
            pub fn as_bytes(&self) -> &[u8] {
                unsafe {
                    std::slice::from_raw_parts(self as *const _ as *const u8, size_of_val(self))
                }
            }
            
            pub fn as_bytes_mut(&mut self) -> &mut [u8] {
                unsafe {
                    std::slice::from_raw_parts_mut(self as *mut _ as *mut u8, size_of_val(self))
                }
            }
        }
    )
}

struct RtsDesc<'m> {
    member: &'m naga::StructMember,
    sized_alias_name: Ident,
    element_type: TokenStream,
}

fn get_rts_desc<'m>(
    path: &TypePath,
    struct_name: &Ident,
    members: &'m [naga::StructMember],
    module: &naga::Module,
    options: WriteOptions<impl WgslTypeMap>,
    demangler: impl Demangle,
) -> Option<RtsDesc<'m>> {
    members
        .iter()
        .find_map(|member| {
            let naga::TypeInner::Array {
                base,
                size: naga::ArraySize::Dynamic,
                ..
            } = module.types[member.ty].inner else { return None };
            
            let element_type = options.type_map.map_type(
                path,
                module,
                &module.types[base],
                demangler.clone(),
            );
            
            Some(RtsDesc {
                member,
                sized_alias_name: Ident::new(&format!("{struct_name}Sized"), Span::call_site()),
                element_type,
            })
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

pub fn rts_traits_shared() -> TokenStream {
    quote! {
        trait RtsSealed {}
        impl<T> RtsSealed for [T] {}
        impl<T, const N: usize> RtsSealed for [T; N] {}
        
        pub trait RtsArrayInit<T> {
            fn as_slice(&self) -> &[T];
        }
        impl<T, E> RtsArrayInit<E> for T
        where T: AsRef<[E]> + ?Sized {
            fn as_slice(&self) -> &[E] {
                self.as_ref()
            }
        }
        
        #[allow(private_bounds)]
        pub trait RtsArray<T>: RtsSealed {}
        impl<T> RtsArray<T> for [T] {}
        impl<T, const N: usize> RtsArray<T> for [T; N] {}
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
