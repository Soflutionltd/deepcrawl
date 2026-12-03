// Copyright 2023 the Vello Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Render an SVG into any impl of [`anyrender::PaintScene`].
//!
//! This currently lacks support for some important SVG features. Known missing features include: masking, filter effects, group backgrounds
//! path shape-rendering, and patterns.

// LINEBENDER LINT SET - lib.rs - v1
// See https://linebender.org/wiki/canonical-lints/
// These lints aren't included in Cargo.toml because they
// shouldn't apply to examples and tests
#![warn(unused_crate_dependencies)]
#![warn(clippy::print_stdout, clippy::print_stderr)]
// END LINEBENDER LINT SET
#![cfg_attr(docsrs, feature(doc_cfg))]
// The following lints are part of the Linebender standard set,
// but resolving them has been deferred for now.
// Feel free to send a PR that solves one or more of these.
#![allow(missing_docs, clippy::shadow_unrelated, clippy::missing_errors_doc)]
#![cfg_attr(test, allow(unused_crate_dependencies))] // Some dev dependencies are only used in tests

mod error;
mod render;
mod util;

pub use error::Error;
pub use usvg;

use anyrender::PaintScene;
use kurbo::Affine;

/// Append an SVG to an [`anyrender::PaintScene`].
///
/// This will draw a red box over (some) unsupported elements.
pub fn render_svg_str<S: PaintScene>(
    scene: &mut S,
    svg: &str,
    transform: Affine,
) -> Result<(), Error> {
    let opt = usvg::Options::default();
    let tree = usvg::Tree::from_str(svg, &opt)?;
    render_svg_tree(scene, &tree, transform);
    Ok(())
}

/// Append an SVG to an [`anyrender::PaintScene`] (with custom error handling).
///
/// See the [module level documentation](crate#unsupported-features) for a list of some unsupported svg features
pub fn render_svg_str_with<S: PaintScene, F: FnMut(&mut S, &usvg::Node)>(
    scene: &mut S,
    svg: &str,
    transform: Affine,
    error_handler: &mut F,
) -> Result<(), Error> {
    let opt = usvg::Options::default();
    let tree = usvg::Tree::from_str(svg, &opt)?;
    render_svg_tree_with(scene, &tree, transform, error_handler);
    Ok(())
}

/// Append a [`usvg::Tree`] to an [`anyrender::PaintScene`].
///
/// This will draw a red box over (some) unsupported elements.
pub fn render_svg_tree<S: PaintScene>(scene: &mut S, svg: &usvg::Tree, transform: Affine) {
    render_svg_tree_with(scene, svg, transform, &mut util::default_error_handler);
}

/// Append a [`usvg::Tree`] to an [`anyrender::PaintScene`] (with custom error handling).
///
/// See the [module level documentation](crate#unsupported-features) for a list of some unsupported svg features
pub fn render_svg_tree_with<S: PaintScene, F: FnMut(&mut S, &usvg::Node)>(
    scene: &mut S,
    svg: &usvg::Tree,
    transform: Affine,
    error_handler: &mut F,
) {
    render::render_group(
        scene,
        svg.root(),
        Affine::IDENTITY,
        transform,
        error_handler,
    );
}

#[cfg(all(test, feature = "text"))]
mod tests {
    use std::sync::Arc;

    use anyrender::{Scene, recording::RenderCommand};
    use kurbo::Affine;

    fn text_parent(group: &usvg::Group) -> Option<&usvg::Group> {
        if group
            .children()
            .iter()
            .any(|node| matches!(node, usvg::Node::Text(_)))
        {
            return Some(group);
        }
        group.children().iter().find_map(|node| match node {
            usvg::Node::Group(child) => text_parent(child),
            _ => None,
        })
    }

    #[test]
    fn flattened_text_keeps_ancestor_and_tree_placement_exactly_once() {
        let mut fonts = usvg::fontdb::Database::new();
        fonts.load_font_data(include_bytes!("../../../assets/fonts/roboto/Roboto.ttf").to_vec());
        let tree = usvg::Tree::from_str(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><g transform="translate(10 7)"><g transform="translate(13 10)"><text y="30">A</text></g></g></svg>"#,
            &usvg::Options { fontdb: Arc::new(fonts), font_family: "Roboto".into(), ..Default::default() },
        ).unwrap();
        let parent = text_parent(tree.root()).expect("shaped text");
        let usvg::Node::Text(text) = &parent.children()[0] else {
            panic!("text")
        };
        let glyph = text
            .flattened()
            .children()
            .iter()
            .find_map(|node| match node {
                usvg::Node::Path(path) => Some(path),
                _ => None,
            })
            .expect("glyph outline");
        let global = Affine::translate((100.0, 200.0)) * Affine::scale(1.5);
        for placement in [Affine::IDENTITY, Affine::translate((70.0, 90.0))] {
            let mut scene = Scene::new();
            crate::render::render_group(&mut scene, parent, placement, global, &mut |_, _| {
                panic!("unsupported node")
            });
            let fills = scene
                .commands
                .iter()
                .filter_map(|command| match command {
                    RenderCommand::Fill(fill) => Some(fill.transform),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(
                fills,
                [global * placement * crate::util::to_affine(&glyph.abs_transform())]
            );
        }
    }
}
