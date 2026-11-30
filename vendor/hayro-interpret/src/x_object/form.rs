use super::xobject_oc;
use crate::context::Context;
use crate::device::Device;
use crate::color::ColorSpace;
use crate::interpret::interpret_dyn;
use crate::{ClipPath, FillRule, GroupAttributes};
use hayro_syntax::content::TypedIter;
use hayro_syntax::object::{Dict, Object};
use hayro_syntax::object::Stream;
use hayro_syntax::object::dict::keys::*;
use hayro_syntax::page::Resources;
use kurbo::{Affine, Rect, Shape};
use std::borrow::Cow;

pub(crate) struct FormXObject<'a> {
    pub(crate) decoded: Cow<'a, [u8]>,
    pub(crate) matrix: Affine,
    pub(crate) bbox: [f32; 4],
    is_transparency_group: bool,
    pub(crate) dict: Dict<'a>,
    pub(crate) resources: Option<Resources<'a>>,
}

impl<'a> FormXObject<'a> {
    pub(crate) fn new(stream: &Stream<'a>) -> Option<Self> {
        let dict = stream.dict();

        let decoded = stream.decoded_data().ok()?;
        let resources = dict.get(RESOURCES).map(Resources::new);

        let matrix = Affine::new(
            dict.get::<[f64; 6]>(MATRIX)
                .unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
        );
        let bbox = dict.get::<[f32; 4]>(BBOX)?;
        // pdfrust: `/I`, `/K` and `/CS` are read in `group_attributes`.
        let is_transparency_group = dict.get::<Dict<'_>>(GROUP).is_some();

        Some(Self {
            decoded,
            matrix,
            is_transparency_group,
            bbox,
            dict: dict.clone(),
            resources,
        })
    }

    /// pdfrust: the `/Group` dictionary's `/I`, `/K` and `/CS` (default
    /// attributes if this form is not a group).
    pub(crate) fn group_attributes(&self, context: &Context<'a>) -> GroupAttributes {
        let Some(group) = self.dict.get::<Dict<'_>>(GROUP) else {
            return GroupAttributes::default();
        };
        GroupAttributes {
            isolated: group.get::<bool>(I).unwrap_or(false),
            knockout: group.get::<bool>(K).unwrap_or(false),
            color_space: self.group_color_space(context),
        }
    }

    /// pdfrust: the `/Group` `/CS`, if given and valid.
    pub(crate) fn group_color_space(&self, context: &Context<'a>) -> Option<ColorSpace> {
        let cs = self.dict.get::<Dict<'_>>(GROUP)?.get::<Object<'_>>(CS)?;
        ColorSpace::new(cs.clone(), &context.interpreter_cache.object_cache).or_else(|| {
            // A name of a colour space resource of the form (not valid, but
            // seen in the wild).
            let name = cs.into_name()?;
            let resources = self.resources.as_ref()?;
            ColorSpace::new(
                resources.get_color_space(&name)?,
                &context.interpreter_cache.object_cache,
            )
        })
    }

    pub(crate) fn draw(
        &self,
        resources: &Resources<'a>,
        context: &mut Context<'a>,
        device: &mut dyn Device<'a>,
    ) {
        if !context.ocg_state.is_visible() {
            return;
        }

        if !context.begin_nested_interpretation() {
            return;
        }

        let has_oc = xobject_oc(&self.dict, context);
        if !context.ocg_state.is_visible() {
            if has_oc {
                context.ocg_state.end_marked_content();
            }
            context.end_nested_interpretation();
            return;
        }

        let iter = TypedIter::new(self.decoded.as_ref());

        context.path_mut().truncate(0);
        context.save_state();
        context.pre_concat_affine(self.matrix);
        context.push_root_transform();

        if self.is_transparency_group {
            let attributes = self.group_attributes(context);
            device.push_transparency_group_with(
                context.fill_paint().alpha,
                std::mem::take(&mut context.compositing_mut().soft_mask),
                std::mem::take(&mut context.compositing_mut().blend_mode),
                &attributes,
            );

            context.fill_paint_mut().alpha = 1.0;
            context.stroke_paint_mut().alpha = 1.0;
        }

        device.push_clip_path(&ClipPath {
            path: context.ctm()
                * Rect::new(
                    self.bbox[0] as f64,
                    self.bbox[1] as f64,
                    self.bbox[2] as f64,
                    self.bbox[3] as f64,
                )
                .to_path(0.1),
            fill: FillRule::NonZero,
        });

        interpret_dyn(
            iter,
            self.resources.as_ref().unwrap_or(resources),
            context,
            device,
        );

        device.pop_clip();

        if self.is_transparency_group {
            device.pop_transparency_group();
        }

        context.pop_root_transform();
        context.restore_state(device);

        if has_oc {
            context.ocg_state.end_marked_content();
        }

        context.end_nested_interpretation();
    }
}
