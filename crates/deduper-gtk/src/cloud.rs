//! "Add Cloud Drive": pick a drive set up in rclone (optionally a folder on it), or sign in to a
//! new one. Signing in runs `rclone config create`, which opens the provider's page in the browser.
use crate::state::App;
use adw::prelude::*;
use deduper_core::cloud::{self, Remote, PROVIDERS};
use gtk::glib;
use std::path::PathBuf;
use std::rc::Rc;

pub fn open(app: &Rc<App>) {
    let dlg = adw::Dialog::builder().title("Cloud Drives").content_width(560).content_height(620).build();
    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&adw::HeaderBar::new());
    let page = adw::PreferencesPage::new();
    tv.set_content(Some(&page));
    dlg.set_child(Some(&tv));

    if !cloud::available() {
        let st = adw::StatusPage::builder()
            .icon_name("folder-remote-symbolic")
            .title("Install rclone to use cloud drives")
            .description("Deduper reaches Google Drive, OneDrive, Dropbox, Box, pCloud and MEGA through rclone.\n\nIn a terminal: sudo apt install rclone\n\nThen open this window again.")
            .build();
        tv.set_content(Some(&st));
        dlg.present(Some(&app.window));
        return;
    }

    let intro = adw::PreferencesGroup::new();
    intro.set_description(Some(
        "Files are compared by the checksums your cloud drive already keeps, so nothing is downloaded. Duplicates are moved to a dupes-found folder on the same drive and can be put back from History.",
    ));
    page.add(&intro);

    // Drives already set up.
    let drives = adw::PreferencesGroup::new();
    drives.set_title("Your drives");
    let folder = adw::EntryRow::builder().title("Folder on the drive (empty for the whole drive)").build();
    drives.add(&folder);
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    list.set_margin_top(12);
    drives.add(&list);
    page.add(&drives);

    let refresh: Rc<dyn Fn()> = {
        let app = app.clone();
        let list = list.clone();
        let folder = folder.clone();
        let dlg = dlg.clone();
        Rc::new(move || {
            while let Some(c) = list.first_child() {
                list.remove(&c);
            }
            let rs: Vec<Remote> = match cloud::remotes() {
                Ok(r) => r,
                Err(e) => {
                    list.append(&adw::ActionRow::builder().title("Could not read rclone's drives").subtitle(glib::markup_escape_text(&e).as_str()).build());
                    return;
                }
            };
            if rs.is_empty() {
                list.append(&adw::ActionRow::builder().title("No cloud drives yet").subtitle("Connect one below.").build());
            }
            for r in rs {
                let row = adw::ActionRow::builder().title(glib::markup_escape_text(&r.label()).as_str()).build();
                row.add_prefix(&gtk::Image::from_icon_name("folder-remote-symbolic"));
                let add = gtk::Button::with_label("Add");
                add.set_valign(gtk::Align::Center);
                add.update_property(&[gtk::accessible::Property::Label(&format!("Add {}", r.name))]);
                let app = app.clone();
                let folder = folder.clone();
                let dlg = dlg.clone();
                let name = r.name.clone();
                add.connect_clicked(move |_| {
                    let sub = folder.text().trim().trim_end_matches('/').to_string();
                    let path = format!("{}:{}", name, sub);
                    app.add_root(PathBuf::from(path), false);
                    dlg.close();
                });
                row.add_suffix(&add);
                row.set_activatable_widget(Some(&add));
                list.append(&row);
            }
        })
    };
    refresh();

    // Connect a new one.
    let connect = adw::PreferencesGroup::new();
    connect.set_title("Connect a drive");
    connect.set_description(Some(
        "Your browser opens the provider's sign-in page. Deduper never sees your password; rclone keeps the access token on this computer.",
    ));
    let names: Vec<&str> = PROVIDERS.iter().map(|(_, l)| *l).collect();
    let provider = adw::ComboRow::builder().title("Provider").model(&gtk::StringList::new(&names)).build();
    let name = adw::EntryRow::builder().title("Name").text("gdrive").build();
    let go = gtk::Button::with_label("Connect");
    go.add_css_class("suggested-action");
    go.add_css_class("pill");
    go.set_halign(gtk::Align::Center);
    go.set_margin_top(12);
    let spinner = gtk::Spinner::new();
    let status = gtk::Label::new(None);
    status.set_wrap(true);
    status.add_css_class("dim-label");
    status.set_margin_top(6);
    connect.add(&provider);
    connect.add(&name);
    connect.add(&go);
    connect.add(&spinner);
    connect.add(&status);
    page.add(&connect);
    {
        let name = name.clone();
        provider.connect_selected_notify(move |p| {
            let short = ["gdrive", "onedrive", "dropbox", "box", "pcloud", "mega"];
            name.set_text(short.get(p.selected() as usize).unwrap_or(&"drive"));
        });
    }
    {
        let refresh = refresh.clone();
        let (provider, name, spinner, status) = (provider.clone(), name.clone(), spinner.clone(), status.clone());
        go.connect_clicked(move |b| {
            let kind = PROVIDERS[provider.selected() as usize % PROVIDERS.len()].0.to_string();
            let n = name.text().trim().to_string();
            if cloud::remotes().unwrap_or_default().iter().any(|r| r.name == n) {
                status.set_text(&format!("You already have a drive called \"{}\". Pick another name.", n));
                return;
            }
            if !cloud::supports(&kind) {
                status.set_text("This copy of rclone can't reach this provider (some Linux distributions leave MEGA out). Install rclone from rclone.org, then try again.");
                return;
            }
            if kind == "mega" {
                status.set_text("MEGA signs in with your email and password, which rclone asks for in a terminal: run  rclone config  and choose MEGA, then reopen this window.");
                return;
            }
            b.set_sensitive(false);
            spinner.start();
            status.set_text("Waiting for you to sign in in the browser…");
            let (tx, rx) = async_channel::bounded::<Result<(), String>>(1);
            let n2 = n.clone();
            std::thread::spawn(move || {
                let _ = tx.send_blocking(cloud::connect(&n2, &kind));
            });
            let (b, spinner, status, refresh) = (b.clone(), spinner.clone(), status.clone(), refresh.clone());
            glib::spawn_future_local(async move {
                let r = rx.recv().await.unwrap_or_else(|_| Err("stopped".into()));
                spinner.stop();
                b.set_sensitive(true);
                match r {
                    Ok(()) => status.set_text(&format!("Connected \"{}\". Add it above.", n)),
                    Err(e) => status.set_text(&format!("Could not connect: {}", e)),
                }
                refresh();
            });
        });
    }
    dlg.present(Some(&app.window));
}
