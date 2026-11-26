//! First-run tour: four short pages, shown once when there are no saved settings yet.
use crate::i18n::{n_, tr};
use crate::state::App;
use adw::prelude::*;
use std::rc::Rc;

const PAGES: [(&str, &str, &str); 4] = [
    ("dev.deduper.Deduper", n_("Welcome to Deduper"), n_("Find copies of your documents, ebooks, photos, videos and music, and keep exactly one of each.")),
    ("folder-symbolic", n_("Choose folders"), n_("Add the folders to look in. Mark your main library as Protected: it is compared against but never changed.")),
    (
        "system-search-symbolic",
        n_("Scan and review"),
        n_("Scanning only reads. Identical copies are selected for you; similar photos, songs and documents wait for your review."),
    ),
    (
        "edit-undo-symbolic",
        n_("Nothing is lost"),
        n_("Duplicates are moved to a dupes-found folder on the same drive or to the Trash. Every clean-up can be undone from History."),
    ),
];

pub fn open(app: &Rc<App>) {
    let dlg = adw::Dialog::new();
    dlg.set_title(&tr("Welcome"));
    dlg.set_content_width(520);
    dlg.set_content_height(460);
    let carousel = adw::Carousel::new();
    carousel.set_vexpand(true);
    for (icon, title, body) in PAGES {
        let p = adw::StatusPage::builder().icon_name(icon).title(tr(title)).description(tr(body)).build();
        p.set_hexpand(true);
        carousel.append(&p);
    }
    let dots = adw::CarouselIndicatorDots::new();
    dots.set_carousel(Some(&carousel));
    let skip = gtk::Button::with_label(&tr("Skip"));
    skip.add_css_class("flat");
    let next = gtk::Button::with_label(&tr("Next"));
    next.add_css_class("suggested-action");
    next.add_css_class("pill");
    let bar = gtk::CenterBox::new();
    bar.set_margin_start(18);
    bar.set_margin_end(18);
    bar.set_margin_bottom(18);
    bar.set_start_widget(Some(&skip));
    bar.set_center_widget(Some(&dots));
    bar.set_end_widget(Some(&next));
    let b = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let header = adw::HeaderBar::new();
    header.set_show_title(false);
    b.append(&header);
    b.append(&carousel);
    b.append(&bar);
    dlg.set_child(Some(&b));
    {
        let next = next.clone();
        carousel.connect_page_changed(move |c, i| {
            next.set_label(&tr(if i + 1 >= c.n_pages() { "Get Started" } else { "Next" }));
        });
    }
    {
        let dlg = dlg.clone();
        let carousel = carousel.clone();
        next.connect_clicked(move |_| {
            let i = carousel.position().round() as u32;
            if i + 1 >= carousel.n_pages() {
                dlg.close();
            } else {
                carousel.scroll_to(&carousel.nth_page(i + 1), true);
            }
        });
    }
    {
        let dlg = dlg.clone();
        skip.connect_clicked(move |_| {
            dlg.close();
        });
    }
    {
        // Closing the tour by any route counts as seen.
        let app = app.clone();
        dlg.connect_closed(move |_| app.save_settings());
    }
    dlg.present(Some(&app.window));
}
