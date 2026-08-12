use std::collections::BTreeMap;
use std::fmt::Debug;
use crate::{Demangle, TypePath};
use naga::StructMember;
use proc_macro2::{Literal, TokenStream};
use quote::quote;

pub fn global_shader_stages(module: &naga::Module) -> BTreeMap<String, wgpu::ShaderStages> {
    // Collect the shader stages for all entries that access a global variable.
    // This is referred to as being "statically accessed" in the WGSL specification.
    let mut global_stages = BTreeMap::new();

    for entry in &module.entry_points {
        let stage = naga_stages(entry.stage);
        update_stages(module, &entry.function, &mut global_stages, stage);
    }

    global_stages
}

const fn naga_stages(stage: naga::ShaderStage) -> wgpu::ShaderStages {
    match stage {
        naga::ShaderStage::Vertex => wgpu::ShaderStages::VERTEX,
        naga::ShaderStage::Fragment => wgpu::ShaderStages::FRAGMENT,
        naga::ShaderStage::Compute => wgpu::ShaderStages::COMPUTE,
        naga::ShaderStage::Task => wgpu::ShaderStages::TASK,
        naga::ShaderStage::Mesh => wgpu::ShaderStages::MESH,
        naga::ShaderStage::RayGeneration => wgpu::ShaderStages::RAY_GENERATION,
        naga::ShaderStage::Miss => wgpu::ShaderStages::MISS,
        naga::ShaderStage::AnyHit => wgpu::ShaderStages::ANY_HIT,
        naga::ShaderStage::ClosestHit => wgpu::ShaderStages::CLOSEST_HIT,
    }
}

fn update_stages_blocks(
    module: &naga::Module,
    block: &naga::Block,
    global_stages: &mut BTreeMap<String, wgpu::ShaderStages>,
    stage: wgpu::ShaderStages,
) {
    for statement in block.iter() {
        match statement {
            naga::Statement::Block(block) => {
                update_stages_blocks(module, block, global_stages, stage);
            }
            naga::Statement::If { accept, reject, .. } => {
                update_stages_blocks(module, accept, global_stages, stage);
                update_stages_blocks(module, reject, global_stages, stage);
            }
            naga::Statement::Switch { cases, .. } => {
                for c in cases {
                    update_stages_blocks(module, &c.body, global_stages, stage);
                }
            }
            naga::Statement::Loop {
                body, continuing, ..
            } => {
                update_stages_blocks(module, body, global_stages, stage);
                update_stages_blocks(module, continuing, global_stages, stage);
            }
            naga::Statement::Call { function, .. } => {
                update_stages(module, &module.functions[*function], global_stages, stage);
            }
            _ => (),
        }
    }
}

fn update_stages(
    module: &naga::Module,
    function: &naga::Function,
    global_stages: &mut BTreeMap<String, wgpu::ShaderStages>,
    stage: wgpu::ShaderStages,
) {
    // Search the function body to find function call statements
    update_stages_blocks(module, &function.body, global_stages, stage);

    // Search the function body to find used globals.
    for (_, e) in function.expressions.iter() {
        match e {
            naga::Expression::GlobalVariable(g) => {
                let global = &module.global_variables[*g];
                if let Some(name) = &global.name {
                    let stages = global_stages
                        .entry(name.clone())
                        .or_insert(wgpu::ShaderStages::NONE);
                    *stages = stages.union(stage);
                }
            }
            naga::Expression::CallResult(f) => {
                // Function call expressions
                update_stages(module, &module.functions[*f], global_stages, stage);
            }
            _ => (),
        }
    }
}

pub fn buffer_binding_type(storage: naga::AddressSpace) -> TokenStream {
    match storage {
        naga::AddressSpace::Uniform => quote!(wgpu::BufferBindingType::Uniform),
        naga::AddressSpace::Storage { access } => {
            let _is_read = access.contains(naga::StorageAccess::LOAD);
            let is_write = access.contains(naga::StorageAccess::STORE);

            // TODO: Is this correct?
            if is_write {
                quote!(wgpu::BufferBindingType::Storage { read_only: false })
            } else {
                quote!(wgpu::BufferBindingType::Storage { read_only: true })
            }
        }
        // This case is technically invalid.
        // Return a default to allow users to see the wgpu validation error.
        _ => quote!(wgpu::BufferBindingType::Uniform),
    }
}

fn scalar_type(scalar: naga::Scalar) -> naga::Type {
    naga::Type {
        inner: naga::TypeInner::Scalar(scalar),
        name: None,
    }
}

pub unsafe trait WgslTypeMap: Clone + Copy {
    fn map_type(&self, path: &TypePath, module: &naga::Module, ty: &naga::Type, demangler: impl Demangle) -> TokenStream {
        use naga::{Type, TypeInner, ScalarKind, VectorSize};
        
        if let Some(ty) = self.map_type_override(path, module, ty, demangler.clone()) {
            return ty;
        }
        
        match &ty.inner {
            TypeInner::Scalar(scalar) => match (scalar.kind, scalar.width) {
                (ScalarKind::Sint, 1) => quote!(i8),
                (ScalarKind::Uint, 1) => quote!(u8),
                (ScalarKind::Sint, 2) => quote!(i16),
                (ScalarKind::Uint, 2) => quote!(u16),
                (ScalarKind::Sint, 4) => quote!(i32),
                (ScalarKind::Uint, 4) => quote!(u32),
                (ScalarKind::Float, 2) => quote!(half::f16),
                (ScalarKind::Float, 4) => quote!(f32),
                (ScalarKind::Float, 8) => quote!(f64),
                (ScalarKind::Bool, _) => quote!(bool),
                _ => panic!("Unsupported scalar type {scalar:?}"),
            },
            TypeInner::Vector { size, scalar } => {
                let element_type = self.map_type(path, module, &scalar_type(*scalar), demangler);
                let size = Literal::usize_unsuffixed(*size as usize);
                
                quote!([#element_type; #size])
            },
            TypeInner::Matrix {
                columns,
                rows,
                scalar,
            } => {
                let element_type = self.map_type(path, module, &scalar_type(*scalar), demangler);
                let rows = Literal::usize_unsuffixed(*rows as usize);
                let columns = Literal::usize_unsuffixed(*columns as usize);
                
                quote!([[#element_type; #rows]; #columns])
            },
            TypeInner::Image { .. } => todo!(),
            TypeInner::Sampler { .. } => todo!(),
            TypeInner::Atomic(scalar) => self.map_type(path, module, &scalar_type(*scalar), demangler),
            TypeInner::Pointer { base: _, space: _ } => todo!(),
            TypeInner::ValuePointer { .. } => todo!(),
            TypeInner::Array {
                base,
                size: naga::ArraySize::Constant(size),
                stride: _,
            } => {
                let element_type = &module.types[*base];
                
                // Expand 3-row matrices and vectors to 4-row in order to remove stride padding
                let element_type = match element_type.inner {
                    TypeInner::Vector {
                        scalar,
                        size: VectorSize::Tri,
                    } => &Type {
                        inner: TypeInner::Vector { scalar, size: VectorSize::Quad },
                        name: ty.name.clone(),
                    },
                    TypeInner::Matrix {
                        scalar,
                        columns,
                        rows: VectorSize::Tri,
                    } => &Type {
                        inner: TypeInner::Matrix { scalar, columns, rows: VectorSize::Quad },
                        name: ty.name.clone(),
                    },
                    _ => element_type,
                };
                
                let element_type = self.map_type(path, module, &element_type, demangler);
                let count = Literal::usize_unsuffixed(size.get() as usize);
                
                quote!([#element_type; #count])
            }
            TypeInner::Array {
                size: naga::ArraySize::Dynamic,
                ..
            } => {
                panic!(
                    "Runtime-sized arrays can only be used in variable declarations or as the last field of a struct."
                );
            }
            TypeInner::Struct {
                members: _,
                span: _,
            } => {
                let member_path = demangler.demangle(ty.name.as_ref().unwrap());
                
                // Use relative paths since we don't know the generated code's root path.
                path.parent.relative_path(&member_path)
            }
            TypeInner::BindingArray { base: _, size: _ } => todo!(),
            TypeInner::AccelerationStructure { .. } => todo!(),
            TypeInner::RayQuery { .. } => todo!(),
            TypeInner::Array {
                size: naga::ArraySize::Pending(_),
                ..
            } => todo!(),
            TypeInner::CooperativeMatrix { .. } => todo!(),
        }
    }
    
    fn map_type_override(&self, path: &TypePath, module: &naga::Module, ty: &naga::Type, demangler: impl Demangle) -> Option<TokenStream>;
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub struct RustWgslTypeMap;

unsafe impl WgslTypeMap for RustWgslTypeMap {
    fn map_type_override(&self, _path: &TypePath, _module: &naga::Module, _ty: &naga::Type, _demangler: impl Demangle) -> Option<TokenStream> {
        None
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub struct NalgebraWgslTypeMap;

unsafe impl WgslTypeMap for NalgebraWgslTypeMap {
    fn map_type_override(&self, path: &TypePath, module: &naga::Module, ty: &naga::Type, demangler: impl Demangle) -> Option<TokenStream> {
        use naga::{TypeInner};
        
        Some(match &ty.inner {
            TypeInner::Vector { size, scalar } => {
                let element_type = self.map_type(path, module, &scalar_type(*scalar), demangler);
                let size = Literal::usize_unsuffixed(*size as usize);
                
                quote!(nalgebra::SVector<#element_type, #size>)
            }
            TypeInner::Matrix {
                columns,
                rows,
                scalar,
            } => {
                let element_type = self.map_type(path, module, &scalar_type(*scalar), demangler);
                let rows = Literal::usize_unsuffixed(*rows as usize);
                let columns = Literal::usize_unsuffixed(*columns as usize);
                
                quote!(nalgebra::SMatrix<#element_type, #rows, #columns>)
            }
            _ => return None,
        })
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub struct GlamWgslTypeMap;

unsafe impl WgslTypeMap for GlamWgslTypeMap {
    fn map_type_override(&self, _path: &TypePath, _module: &naga::Module, ty: &naga::Type, _demangler: impl Demangle) -> Option<TokenStream> {
        use naga::{TypeInner, VectorSize, ScalarKind};
        
        Some(match &ty.inner {
            TypeInner::Vector { size, scalar } => match (size, scalar.kind, scalar.width) {
                (VectorSize::Bi, ScalarKind::Float, 4) => quote!(glam::Vec2),
                (VectorSize::Tri, ScalarKind::Float, 4) => quote!(glam::Vec3),
                (VectorSize::Quad, ScalarKind::Float, 4) => quote!(glam::Vec4),
                (VectorSize::Bi, ScalarKind::Float, 8) => quote!(glam::DVec2),
                (VectorSize::Tri, ScalarKind::Float, 8) => quote!(glam::DVec3),
                (VectorSize::Quad, ScalarKind::Float, 8) => quote!(glam::DVec4),
                (VectorSize::Bi, ScalarKind::Uint, 4) => quote!(glam::UVec2),
                (VectorSize::Tri, ScalarKind::Uint, 4) => quote!(glam::UVec3),
                (VectorSize::Quad, ScalarKind::Uint, 4) => quote!(glam::UVec4),
                (VectorSize::Bi, ScalarKind::Sint, 4) => quote!(glam::IVec2),
                (VectorSize::Tri, ScalarKind::Sint, 4) => quote!(glam::IVec3),
                (VectorSize::Quad, ScalarKind::Sint, 4) => quote!(glam::IVec4),
                _ => return None,
            },
            TypeInner::Matrix {
                columns,
                rows,
                scalar,
            } => match (columns, rows, scalar.kind, scalar.width) {
                (VectorSize::Bi, VectorSize::Bi, ScalarKind::Float, 4) => quote!(glam::Mat2),
                (VectorSize::Tri, VectorSize::Tri, ScalarKind::Float, 4) => quote!(glam::Mat3),
                (VectorSize::Quad, VectorSize::Quad, ScalarKind::Float, 4) => quote!(glam::Mat4),
                (VectorSize::Bi, VectorSize::Bi, ScalarKind::Float, 8) => quote!(glam::DMat2),
                (VectorSize::Tri, VectorSize::Tri, ScalarKind::Float, 8) => quote!(glam::DMat3),
                (VectorSize::Quad, VectorSize::Quad, ScalarKind::Float, 8) => quote!(glam::DMat4),
                _ => return None,
            }
            _ => return None,
        })
    }
}

pub fn vertex_format(ty: &naga::Type) -> wgpu::VertexFormat {
    // Not all wgsl types work as vertex attributes in wgpu.
    match &ty.inner {
        naga::TypeInner::Scalar(scalar) => match (scalar.kind, scalar.width) {
            (naga::ScalarKind::Sint, 4) => wgpu::VertexFormat::Sint32,
            (naga::ScalarKind::Uint, 4) => wgpu::VertexFormat::Uint32,
            (naga::ScalarKind::Float, 2) => wgpu::VertexFormat::Float16,
            (naga::ScalarKind::Float, 4) => wgpu::VertexFormat::Float32,
            (naga::ScalarKind::Float, 8) => wgpu::VertexFormat::Float64,
            _ => unreachable!(),
        },
        naga::TypeInner::Vector { size, scalar } => match size {
            naga::VectorSize::Bi => match (scalar.kind, scalar.width) {
                (naga::ScalarKind::Sint, 1) => wgpu::VertexFormat::Sint8x2,
                (naga::ScalarKind::Uint, 1) => wgpu::VertexFormat::Uint8x2,
                (naga::ScalarKind::Sint, 2) => wgpu::VertexFormat::Sint16x2,
                (naga::ScalarKind::Uint, 2) => wgpu::VertexFormat::Uint16x2,
                (naga::ScalarKind::Uint, 4) => wgpu::VertexFormat::Uint32x2,
                (naga::ScalarKind::Sint, 4) => wgpu::VertexFormat::Sint32x2,
                (naga::ScalarKind::Float, 2) => wgpu::VertexFormat::Float16x2,
                (naga::ScalarKind::Float, 4) => wgpu::VertexFormat::Float32x2,
                (naga::ScalarKind::Float, 8) => wgpu::VertexFormat::Float64x2,
                _ => unreachable!(),
            },
            naga::VectorSize::Tri => match (scalar.kind, scalar.width) {
                (naga::ScalarKind::Uint, 4) => wgpu::VertexFormat::Uint32x3,
                (naga::ScalarKind::Sint, 4) => wgpu::VertexFormat::Sint32x3,
                (naga::ScalarKind::Float, 4) => wgpu::VertexFormat::Float32x3,
                (naga::ScalarKind::Float, 8) => wgpu::VertexFormat::Float64x3,
                _ => unreachable!(),
            },
            naga::VectorSize::Quad => match (scalar.kind, scalar.width) {
                (naga::ScalarKind::Sint, 1) => wgpu::VertexFormat::Sint8x4,
                (naga::ScalarKind::Uint, 1) => wgpu::VertexFormat::Uint8x4,
                (naga::ScalarKind::Sint, 2) => wgpu::VertexFormat::Sint16x4,
                (naga::ScalarKind::Uint, 2) => wgpu::VertexFormat::Uint16x4,
                (naga::ScalarKind::Uint, 4) => wgpu::VertexFormat::Uint32x4,
                (naga::ScalarKind::Sint, 4) => wgpu::VertexFormat::Sint32x4,
                (naga::ScalarKind::Float, 2) => wgpu::VertexFormat::Float16x4,
                (naga::ScalarKind::Float, 4) => wgpu::VertexFormat::Float32x4,
                (naga::ScalarKind::Float, 8) => wgpu::VertexFormat::Float64x4,
                _ => unimplemented!(),
            },
        },
        _ => todo!(), // are these types even valid as attributes?
    }
}

#[derive(PartialEq, Eq)]
pub struct VertexInput {
    pub name: TypePath,
    pub fields: Vec<(u32, StructMember)>,
}

// TODO: Handle errors.
// Collect the necessary data to generate an equivalent Rust struct.
pub fn get_vertex_input_structs(module: &naga::Module, demangler: impl Demangle) -> Vec<VertexInput> {
    let mut structs: Vec<_> = module
        .entry_points
        .iter()
        .filter(|e| e.stage == naga::ShaderStage::Vertex)
        .flat_map(|vertex_entry| vertex_entry_structs(vertex_entry, module, demangler.clone()))
        .collect();

    // Remove structs that are used more than once.
    structs.sort_by_key(|s| s.name.name.clone());
    structs.dedup_by_key(|s| s.name.name.clone());

    structs
}

pub fn vertex_entry_structs(
    vertex_entry: &naga::EntryPoint,
    module: &naga::Module,
    demangler: impl Demangle,
) -> Vec<VertexInput> {
    // An argument has to have a binding unless it is a structure.
    vertex_entry
        .function
        .arguments
        .iter()
        .filter(|a| a.binding.is_none())
        .filter_map(|argument| {
            let arg_type = &module.types[argument.ty];
            vertex_entry_struct(arg_type, demangler.clone())
        })
        .collect()
}

pub fn vertex_entry_struct(arg_type: &naga::Type, demangler: impl Demangle) -> Option<VertexInput> {
    match &arg_type.inner {
        naga::TypeInner::Struct { members, span: _ } => {
            let input = VertexInput {
                name: demangler.demangle(arg_type.name.as_ref()?),
                fields: members
                    .iter()
                    .filter_map(|member| {
                        // Skip builtins since they have no location binding.
                        match member.binding.as_ref().unwrap() {
                            naga::Binding::BuiltIn(_) => None,
                            naga::Binding::Location { location, .. } => {
                                Some((*location, member.clone()))
                            }
                        }
                    })
                    .collect(),
            };

            Some(input)
        }
        _ => None,
    }
}
