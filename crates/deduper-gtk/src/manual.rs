//! User Manual: the chapters of data/manual.md, built into the binary, shown with a chapter list,
//! a search field and an "Open in Browser" button for the HTML copy installed with the package.
use crate::state::App;
use adw::prelude::*;
use gtk::glib;
use std::rc::Rc;

const SOURCE: &str = include_str!("../../../data/manual.md");
const HTML_COPY: &str = "/usr/share/deduper/manual.html";

#[derive(Clone, Debug, PartialEq)]
enum Block {
    Heading(String),
    Para(String),
    Bullet(String),
    Number(u32, String),
}

#[derive(Clone, Debug)]
struct Chapter {
    title: String,
    blocks: Vec<Block>,
}

fn parse(src: &str) -> Vec<Chapter> {
    let mut out: Vec<Chapter> = Vec::new();
    let mut para = String::new();
    let flush = |para: &mut String, out: &mut Vec<Chapter>| {
        if !para.trim().is_empty() {
            if let Some(c) = out.last_mut() {
                c.blocks.push(Block::Para(para.trim().to_string()));
            }
        }
        para.clear();
    };
    for line in src.lines() {
        let t = line.trim_end();
        if let Some(h) = t.strip_prefix("# ") {
            flush(&mut para, &mut out);
            out.push(Chapter { title: h.trim().to_string(), blocks: vec![] });
        } else if let Some(h) = t.strip_prefix("## ") {
            flush(&mut para, &mut out);
            if let Some(c) = out.last_mut() {
                c.blocks.push(Block::Heading(h.trim().to_string()));
            }
        } else if let Some(b) = t.strip_prefix("- ") {
            flush(&mut para, &mut out);
            if let Some(c) = out.last_mut() {
                c.blocks.push(Block::Bullet(b.trim().to_string()));
            }
        } else if let Some((n, rest)) = t.split_once(". ").filter(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())) {
            flush(&mut para, &mut out);
            if let Some(c) = out.last_mut() {
                c.blocks.push(Block::Number(n.parse().unwrap_or(1), rest.trim().to_string()));
            }
        } else if t.trim().is_empty() {
            flush(&mut para, &mut out);
        } else {
            if !para.is_empty() {
                para.push(' ');
            }
            para.push_str(t.trim());
        }
    }
    flush(&mut para, &mut out);
    out
}

/// `**bold**` and `` `code` `` to Pango markup (everything else escaped).
fn markup(s: &str) -> String {
    let mut o = String::new();
    let mut bold = false;
    let mut code = false;
    let mut rest = s;
    while !rest.is_empty() {
        if !code && rest.starts_with("**") {
            o.push_str(if bold { "</b>" } else { "<b>" });
            bold = !bold;
            rest = &rest[2..];
        } else if rest.starts_with('`') {
            o.push_str(if code { "</tt>" } else { "<tt>" });
            code = !code;
            rest = &rest[1..];
        } else {
            let c = rest.chars().next().unwrap();
            o.push_str(&glib::markup_escape_text(&c.to_string()));
            rest = &rest[c.len_utf8()..];
        }
    }
    if code {
        o.push_str("</tt>");
    }
    if bold {
        o.push_str("</b>");
    }
    o
}

fn plain(c: &Chapter) -> String {
    let mut s = c.title.to_lowercase();
    for b in &c.blocks {
        let t = match b {
            Block::Heading(t) | Block::Para(t) | Block::Bullet(t) | Block::Number(_, t) => t,
        };
        s.push(' ');
        s.push_str(&t.replace("**", "").replace('`', "").to_lowercase());
    }
    s
}

fn label(text: &str, classes: &[&str]) -> gtk::Label {
    let l = gtk::Label::new(None);
    l.set_markup(text);
    l.set_wrap(true);
    l.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    l.set_xalign(0.0);
    l.set_selectable(true);
    for c in classes {
        l.add_css_class(c);
    }
    l
}

fn chapter_page(c: &Chapter) -> gtk::Widget {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 10);
    b.set_margin_top(18);
    b.set_margin_bottom(32);
    b.set_margin_start(24);
    b.set_margin_end(24);
    b.append(&label(&glib::markup_escape_text(&c.title), &["title-1"]));
    for blk in &c.blocks {
        match blk {
            Block::Heading(t) => {
                let l = label(&markup(t), &["title-4"]);
                l.set_margin_top(10);
                b.append(&l);
            }
            Block::Para(t) => b.append(&label(&markup(t), &["body"])),
            Block::Bullet(t) | Block::Number(_, t) => {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                row.set_margin_start(8);
                let mark = match blk {
                    Block::Number(n, _) => format!("{}.", n),
                    _ => "•".into(),
                };
                let m = gtk::Label::new(Some(&mark));
                m.set_valign(gtk::Align::Start);
                m.set_width_chars(2);
                m.set_xalign(1.0);
                row.append(&m);
                let l = label(&markup(t), &["body"]);
                l.set_hexpand(true);
                row.append(&l);
                b.append(&row);
            }
        }
    }
    let clamp = adw::Clamp::builder().maximum_size(720).child(&b).build();
    gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&clamp).vexpand(true).build().upcast()
}

pub fn open(app: &Rc<App>) {
    let chapters = parse(SOURCE);
    let dlg = adw::Dialog::builder().title("User Manual").content_width(980).content_height(700).build();
    let split = adw::NavigationSplitView::new();
    split.set_min_sidebar_width(220.0);

    // Sidebar: search and chapter list.
    let side_tv = adw::ToolbarView::new();
    let side_hb = adw::HeaderBar::new();
    side_hb.set_show_end_title_buttons(false);
    side_tv.add_top_bar(&side_hb);
    let side = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some("Search the manual"));
    search.set_margin_start(8);
    search.set_margin_end(8);
    let list = gtk::ListBox::new();
    list.add_css_class("navigation-sidebar");
    for c in &chapters {
        let l = gtk::Label::new(Some(&c.title));
        l.set_xalign(0.0);
        l.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let row = gtk::ListBoxRow::new();
        row.set_child(Some(&l));
        list.append(&row);
    }
    let scroll = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&list).vexpand(true).build();
    side.append(&search);
    side.append(&scroll);
    side_tv.set_content(Some(&side));
    split.set_sidebar(Some(&adw::NavigationPage::new(&side_tv, "Contents")));

    // Content.
    let content_tv = adw::ToolbarView::new();
    let content_hb = adw::HeaderBar::new();
    let browser = gtk::Button::from_icon_name("web-browser-symbolic");
    browser.set_tooltip_text(Some("Open the manual in your web browser"));
    browser.update_property(&[gtk::accessible::Property::Label("Open in Browser")]);
    browser.set_visible(std::path::Path::new(HTML_COPY).exists());
    browser.connect_clicked(|_| crate::util::open(std::path::Path::new(HTML_COPY)));
    content_hb.pack_start(&browser);
    content_tv.add_top_bar(&content_hb);
    let stack = gtk::Stack::new();
    stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    for (i, c) in chapters.iter().enumerate() {
        stack.add_named(&chapter_page(c), Some(&i.to_string()));
    }
    let none = adw::StatusPage::builder().icon_name("system-search-symbolic").title("No matches").description("Try another word.").build();
    stack.add_named(&none, Some("none"));
    content_tv.set_content(Some(&stack));
    let content_page = adw::NavigationPage::new(&content_tv, chapters.first().map(|c| c.title.as_str()).unwrap_or("Manual"));
    split.set_content(Some(&content_page));

    {
        let (stack, split, content_page) = (stack.clone(), split.clone(), content_page.clone());
        let titles: Vec<String> = chapters.iter().map(|c| c.title.clone()).collect();
        list.connect_row_selected(move |_, row| {
            let Some(row) = row else { return };
            let i = row.index() as usize;
            stack.set_visible_child_name(&i.to_string());
            content_page.set_title(titles.get(i).map(String::as_str).unwrap_or(""));
            split.set_show_content(true);
        });
    }
    {
        let texts: Vec<String> = chapters.iter().map(plain).collect();
        let (list, stack) = (list.clone(), stack.clone());
        search.connect_search_changed(move |e| {
            let q = e.text().to_lowercase();
            let words: Vec<&str> = q.split_whitespace().collect();
            let mut first = None;
            for (i, t) in texts.iter().enumerate() {
                let hit = words.iter().all(|w| t.contains(w));
                if let Some(r) = list.row_at_index(i as i32) {
                    r.set_visible(hit);
                }
                if hit && first.is_none() {
                    first = Some(i);
                }
            }
            match first {
                Some(i) => {
                    let visible_selected = list.selected_row().is_some_and(|r| r.is_visible());
                    if !visible_selected || !words.is_empty() {
                        list.select_row(list.row_at_index(i as i32).as_ref());
                    }
                }
                None => stack.set_visible_child_name("none"),
            }
        });
    }
    // Escape clears the search, then closes the manual.
    {
        let dlg = dlg.clone();
        search.connect_stop_search(move |e| {
            if e.text().is_empty() {
                dlg.close();
            } else {
                e.set_text("");
            }
        });
    }
    list.select_row(list.row_at_index(0).as_ref());
    // Narrow dialogs show one pane at a time.
    let bp = adw::Breakpoint::new(adw::BreakpointCondition::parse("max-width: 640sp").unwrap());
    bp.add_setter(&split, "collapsed", Some(&true.to_value()));
    dlg.add_breakpoint(bp);
    dlg.set_child(Some(&split));
    // Give keyboard focus back to the window, so shortcuts such as F1 work again.
    {
        let win = app.window.clone();
        dlg.connect_closed(move |_| {
            gtk::prelude::GtkWindowExt::set_focus(&win, None::<&gtk::Widget>);
            win.present();
        });
    }
    dlg.present(Some(&app.window));
    // Typing searches right away.
    search.grab_focus();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_parses_into_chapters() {
        let ch = parse(SOURCE);
        assert!(ch.len() >= 12, "{} chapters", ch.len());
        assert_eq!(ch[0].title, "Getting started");
        assert!(ch.iter().all(|c| !c.blocks.is_empty()));
        assert!(ch.iter().any(|c| c.title == "Saving, exporting and importing"));
        for c in &ch {
            for b in &c.blocks {
                let (Block::Para(t) | Block::Bullet(t) | Block::Number(_, t) | Block::Heading(t)) = b;
                let m = markup(t);
                assert!(gtk::pango::parse_markup(&m, '\0').is_ok(), "bad markup: {}", m);
            }
        }
    }

    #[test]
    fn inline_markup() {
        assert_eq!(markup("a **b** `c<d>` & e"), "a <b>b</b> <tt>c&lt;d&gt;</tt> &amp; e");
    }
}
