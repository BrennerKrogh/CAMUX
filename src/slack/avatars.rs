use eframe::egui::{
    self, Color32, Id, Image, TextureHandle, TextureOptions, Vec2, cache::FramePublisher, load,
};

use crate::theme::Palette;

type RedshiftedAvatars = FramePublisher<Id, TextureHandle>;

pub(super) fn image<'a>(
    ui: &egui::Ui,
    palette: &Palette,
    photo: &'a str,
    size: Vec2,
    radius: u8,
) -> Option<Image<'a>> {
    let image = match palette.terminal_tint {
        None => Image::new(photo),
        Some(tint) => {
            let texture = redshifted_texture(ui.ctx(), photo, tint)?;
            Image::new((texture.id(), texture.size_vec2()))
        }
    };
    Some(image.fit_to_exact_size(size).corner_radius(radius))
}

fn redshifted_texture(ctx: &egui::Context, photo: &str, tint: Color32) -> Option<TextureHandle> {
    let id = Id::unique(("camux::slack::avatar", photo, tint));
    let cached =
        ctx.memory_mut(|memory| memory.caches.cache::<RedshiftedAvatars>().get(&id).cloned());
    let texture = match cached {
        Some(texture) => texture,
        None => {
            let load::ImagePoll::Ready { image } =
                ctx.try_load_image(photo, load::SizeHint::default()).ok()?
            else {
                return None;
            };
            let max_side = ctx.input(|input| input.max_texture_side);
            if image.size.iter().any(|&side| side > max_side) {
                return None;
            }
            let mut image = (*image).clone();
            for color in &mut image.pixels {
                *color = redshift(*color, tint);
            }
            ctx.load_texture("Slack avatar (Night)", image, TextureOptions::LINEAR)
        }
    };
    // Keep the transformed texture while it is in use on either surface.
    ctx.memory_mut(|memory| {
        memory
            .caches
            .cache::<RedshiftedAvatars>()
            .set(id, texture.clone())
    });
    Some(texture)
}

fn redshift(color: Color32, tint: Color32) -> Color32 {
    let [r, g, b, alpha] = color.to_srgba_unmultiplied();
    let light = (0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b)) / 255.0;
    let scale = |channel| (f32::from(channel) * light).round() as u8;
    Color32::from_rgba_unmultiplied(scale(tint.r()), scale(tint.g()), scale(tint.b()), alpha)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;

    #[test]
    fn night_avatars_keep_detail_and_transparency_in_the_theme_hue() {
        let tint = Theme::Night.palette().terminal_tint.unwrap();
        assert_eq!(redshift(Color32::WHITE, tint), tint);
        assert_eq!(redshift(Color32::BLACK, tint), Color32::BLACK);
        assert_eq!(redshift(Color32::TRANSPARENT, tint), Color32::TRANSPARENT);
        let green = redshift(Color32::from_rgba_unmultiplied(0, 255, 0, 128), tint);
        let blue = redshift(Color32::from_rgba_unmultiplied(0, 0, 255, 128), tint);
        assert_eq!(green.a(), 128);
        assert!(green.r() > green.g() && green.r() > blue.r() && blue.r() > 0);
    }
}
