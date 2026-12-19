use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSColor, NSFont, NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold, NSImage,
    NSImageSymbolConfiguration,
};
use objc2_foundation::{NSAttributedString, NSDictionary, NSString};

pub fn font_headline() -> Retained<NSFont> {
    NSFont::systemFontOfSize_weight(13.0, unsafe { NSFontWeightSemibold })
}

pub fn font_row_title() -> Retained<NSFont> {
    NSFont::systemFontOfSize_weight(13.0, unsafe { NSFontWeightMedium })
}

pub fn font_caption() -> Retained<NSFont> {
    NSFont::systemFontOfSize_weight(11.0, unsafe { NSFontWeightRegular })
}

pub fn font_caption_medium() -> Retained<NSFont> {
    NSFont::systemFontOfSize_weight(11.0, unsafe { NSFontWeightMedium })
}

pub fn font_mono_caption() -> Retained<NSFont> {
    NSFont::monospacedSystemFontOfSize_weight(11.0, unsafe { NSFontWeightRegular })
}

pub fn font_menubar_digits() -> Retained<NSFont> {
    NSFont::monospacedDigitSystemFontOfSize_weight(13.0, unsafe { NSFontWeightRegular })
}

pub fn sf_symbol(name: &str, point_size: f64, weight: f64) -> Option<Retained<NSImage>> {
    let ns_name = NSString::from_str(name);
    let img = NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns_name, None)?;
    let cfg = NSImageSymbolConfiguration::configurationWithPointSize_weight(point_size, weight);
    let configured = img.imageWithSymbolConfiguration(&cfg).unwrap_or(img);
    configured.setTemplate(true);
    Some(configured)
}

pub fn status_bar_attributed_title(count: usize, is_error: bool) -> Retained<NSAttributedString> {
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{NSBaselineOffsetAttributeName, NSFontAttributeName, NSForegroundColorAttributeName};
    use objc2_foundation::{NSMutableAttributedString, NSNumber};

    let result = NSMutableAttributedString::new();

    // Small colored dot matching Port Menu's 5.5pt circle.fill
    let dot_color = if is_error {
        NSColor::systemOrangeColor()
    } else if count == 0 {
        NSColor::secondaryLabelColor()
    } else {
        NSColor::systemGreenColor()
    };
    let dot_font = NSFont::systemFontOfSize_weight(8.0, unsafe { NSFontWeightRegular });
    let dot_offset = NSNumber::new_f64(1.2);

    let dot_keys: &[&NSString] = unsafe {
        &[
            NSFontAttributeName,
            NSForegroundColorAttributeName,
            NSBaselineOffsetAttributeName,
        ]
    };
    let dot_vals: &[&AnyObject] = &[&*dot_font, &*dot_color, &*dot_offset];
    let dot_attrs = NSDictionary::from_slices(dot_keys, dot_vals);
    let dot_str = NSString::from_str("●");
    let dot_attr = unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &dot_str,
            Some(&dot_attrs),
        )
    };
    result.appendAttributedString(&dot_attr);

    // Count in monospaced tabular digits
    let count_font = font_menubar_digits();
    let count_keys: &[&NSString] = unsafe { &[NSFontAttributeName] };
    let count_vals: &[&AnyObject] = &[&*count_font];
    let count_attrs = NSDictionary::from_slices(count_keys, count_vals);
    let count_text = NSString::from_str(&format!(" {count}"));
    let count_attr = unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &count_text,
            Some(&count_attrs),
        )
    };
    result.appendAttributedString(&count_attr);

    result.into_super()
}
