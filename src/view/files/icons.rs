//! File browser glyphs on a 16 × 16 logical pixel grid.
use super::*;

type Draw = fn(&mut Icon);
type Vertex = (f32, f32);

struct Icon<'a> {
    window: &'a mut Window,
    origin: Point<Pixels>,
    color: u32,
}

fn icon(color: u32, draw: impl FnOnce(&mut Icon) + 'static) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            draw(&mut Icon {
                window,
                origin: bounds.origin,
                color,
            });
        },
    )
    .size(px(16.))
    .flex_none()
}

impl Icon<'_> {
    fn at(&self, (x, y): Vertex) -> Point<Pixels> {
        self.origin + point(px(x), px(y))
    }

    fn paint(&mut self, path: PathBuilder) {
        if let Ok(path) = path.build() {
            self.window.paint_path(path, rgb(self.color));
        }
    }

    // Batch all strokes of a glyph into a single tessellation.
    fn lines(&mut self, lines: &[&[Vertex]]) {
        let mut path = PathBuilder::stroke(px(1.35));
        for line in lines {
            path.move_to(self.at(line[0]));
            for &p in &line[1..] {
                path.line_to(self.at(p));
            }
        }
        self.paint(path);
    }

    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, solid: bool) {
        let bounds = Bounds::new(self.at((x, y)), size(px(w), px(h)));
        let quad = if solid {
            gpui::fill(bounds, rgb(self.color))
        } else {
            gpui::outline(bounds, rgb(self.color), BorderStyle::Solid).border_widths(px(1.35))
        };
        self.window.paint_quad(quad.corner_radii(px(radius)));
    }

    fn folder(&mut self, open: bool, light: bool) {
        self.color = if light { 0xc48019 } else { 0xd89b37 };
        let right = if open { 13.5 } else { 15. };
        self.rect(1., 2., 6.5, 5., 1.25, true);
        self.rect(1., 3.5, right - 1., 10.5, 1.25, true);
        self.color = 0xffedbf;
        self.rect(2., 5., right - 3., 5., 0.75, true);
        self.color = if light { 0xf3b434 } else { 0xffce65 };
        if open {
            let mut path = PathBuilder::fill();
            path.move_to(self.at((1., 13.5)));
            path.line_to(self.at((3.5, 7.5)));
            path.curve_to(self.at((4.5, 7.)), self.at((3.75, 7.)));
            path.line_to(self.at((15., 7.)));
            path.curve_to(self.at((15.5, 8.)), self.at((16., 7.)));
            path.line_to(self.at((13.25, 13.25)));
            path.curve_to(self.at((12., 14.)), self.at((13., 14.)));
            path.line_to(self.at((2., 14.)));
            path.close();
            self.paint(path);
        } else {
            self.rect(1., 5.75, 14., 8.25, 1.25, true);
        }
    }

    fn page(&mut self) {
        self.lines(&[
            &[
                (9., 1.5),
                (3., 1.5),
                (3., 14.5),
                (13., 14.5),
                (13., 5.5),
                (9., 1.5),
                (9., 5.5),
                (13., 5.5),
            ],
            &[(5., 8.), (11., 8.)],
            &[(5., 11.), (9.5, 11.)],
        ]);
    }

    fn badge(&mut self) {
        self.color = 0x246bb5;
        self.rect(0., 8., 8., 8., 2., true);
        self.color = 0xffffff;
        self.lines(&[
            &[(2., 14.), (5.75, 10.25)],
            &[(2.5, 10.25), (5.75, 10.25), (5.75, 13.5)],
        ]);
    }

    fn transfer(&mut self, upload: bool) {
        let (shoulder, tip) = if upload { (6., 2.) } else { (7., 11.) };
        self.lines(&[
            &[(1.5, 10.), (1.5, 14.), (14.5, 14.), (14.5, 10.)],
            &[(8., 2.), (8., 11.)],
            &[(4., shoulder), (8., tip), (12., shoulder)],
        ]);
    }
}

fn file_style(theme: Theme, name: &str) -> (u32, Draw) {
    let suffix = name.rsplit('.').next().unwrap_or(name).to_ascii_lowercase();
    match suffix.as_str() {
        "sh" | "bash" | "bashrc" | "bash_profile" | "zsh" | "zshrc" | "profile" | "fish"
        | "ps1" | "bat" | "cmd" => (theme.color("amber"), |i| {
            i.rect(1., 2., 14., 12., 2., false);
            i.lines(&[
                &[(4., 5.5), (6.5, 8.), (4., 10.5)],
                &[(8., 10.5), (12., 10.5)],
            ]);
        }),
        "rs" | "py" | "go" | "js" | "jsx" | "ts" | "tsx" | "vue" | "html" | "css" | "java"
        | "c" | "h" | "cpp" | "php" | "rb" | "sql" | "lua" | "xml" | "swift" => {
            (theme.ansi("blue"), |i| {
                i.lines(&[
                    &[(5., 4.5), (1.5, 8.), (5., 11.5)],
                    &[(9.5, 2.5), (6.5, 13.5)],
                    &[(11., 4.5), (14.5, 8.), (11., 11.5)],
                ])
            })
        }
        "json" | "toml" | "ini" | "conf" | "config" | "cfg" | "yaml" | "yml" | "env"
        | "properties" | "gitconfig" => (theme.ansi("cyan"), |i| {
            i.lines(&[&[(1., 5.), (15., 5.)], &[(1., 11.), (15., 11.)]]);
            i.rect(4., 2.5, 2.5, 5., 1., true);
            i.rect(9.5, 8.5, 2.5, 5., 1., true);
        }),
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "7z" | "rar" | "zst" | "jar" => {
            (theme.ansi("magenta"), |i| {
                i.rect(2., 1., 12., 14., 1.5, false);
                i.lines(&[
                    &[(6., 3.), (8., 3.), (8., 5.), (10., 5.)],
                    &[(6., 7.), (8., 7.), (8., 9.)],
                ]);
                i.rect(6., 9., 4., 4., 1., false);
            })
        }
        "jpg" | "jpeg" | "png" | "gif" | "svg" | "webp" | "bmp" | "ico" | "heic" | "avif" => {
            (theme.ansi("green"), |i| {
                i.rect(1., 2., 14., 12., 2., false);
                i.rect(4., 4.5, 2.5, 2.5, 1.25, true);
                i.lines(&[&[(2., 12.), (5., 9.), (7., 11.), (11., 7.), (14., 10.)]]);
            })
        }
        _ => (theme.color("secondary"), |i| i.page()),
    }
}

pub(super) fn entry(
    theme: Theme,
    name: &str,
    directory: bool,
    expanded: bool,
    link: bool,
) -> impl IntoElement + use<> {
    let file = (!directory).then(|| file_style(theme, name));
    icon(file.map_or(0, |f| f.0), move |i| {
        if let Some((_, draw)) = file {
            draw(i);
        } else {
            i.folder(expanded, theme.palette()["scheme"] == "light");
        }
        if link {
            i.badge();
        }
    })
}

pub(super) fn tool(theme: Theme, id: &str, active: bool) -> impl IntoElement + use<> {
    let draw: Draw = match id {
        "tree" => |i| {
            i.lines(&[&[(3., 2.), (3., 12.), (8., 12.)], &[(3., 5.), (8., 5.)]]);
            i.rect(7., 2.5, 7., 5., 1., false);
            i.rect(7., 9.5, 7., 5., 1., false);
        },
        "list" => |i| {
            for y in [3., 8., 13.] {
                i.rect(1., y - 1., 2., 2., 0.5, true);
                i.rect(5., y - 0.7, 10., 1.4, 0.5, true);
            }
        },
        "collapse" => |i| {
            i.lines(&[
                &[(4.5, 1.5), (14.5, 1.5), (14.5, 11.5)],
                &[(4., 9.5), (9., 9.5)],
            ]);
            i.rect(1., 4., 11., 11., 1.5, false);
        },
        "locate" => |i| {
            i.rect(2., 2., 12., 12., 6., false);
            i.rect(6., 6., 4., 4., 2., true);
            i.lines(&[
                &[(8., 0.), (8., 3.)],
                &[(8., 13.), (8., 16.)],
                &[(0., 8.), (3., 8.)],
                &[(13., 8.), (16., 8.)],
            ]);
        },
        "refresh" => |i| {
            let mut p = PathBuilder::stroke(px(1.35));
            p.move_to(i.at((13.75, 9.5)));
            p.arc_to(point(px(6.), px(6.)), px(0.), true, true, i.at((13.5, 5.5)));
            p.move_to(i.at((14., 1.5)));
            p.line_to(i.at((14., 6.)));
            p.line_to(i.at((9.5, 6.)));
            i.paint(p);
        },
        "up" => |i| {
            i.lines(&[
                &[(2.5, 8.), (8., 2.5), (13.5, 8.)],
                &[(8., 2.5), (8., 14.5)],
            ])
        },
        "back" => |i| {
            i.lines(&[
                &[(8., 2.5), (2.5, 8.), (8., 13.5)],
                &[(2.5, 8.), (14.5, 8.)],
            ])
        },
        "search" => |i| {
            i.rect(1., 1., 11., 11., 5.5, false);
            i.lines(&[&[(10., 10.), (14.5, 14.5)]]);
        },
        "upload" => |i| i.transfer(true),
        "download" => |i| i.transfer(false),
        "jobs" => |i| {
            i.rect(2., 1., 12., 14., 1.5, false);
            i.lines(&[
                &[(4.5, 5.), (11.5, 5.)],
                &[(4.5, 9.), (7., 11.5), (11.5, 7.)],
            ]);
        },
        "star" => |i| {
            i.lines(&[&[
                (8., 1.5),
                (10., 5.7),
                (14.5, 6.3),
                (11.2, 9.5),
                (12., 14.),
                (8., 11.8),
                (4., 14.),
                (4.8, 9.5),
                (1.5, 6.3),
                (6., 5.7),
                (8., 1.5),
            ]])
        },
        "bookmarks" => |i| {
            i.lines(&[&[
                (3.5, 2.),
                (12.5, 2.),
                (12.5, 14.),
                (8., 10.5),
                (3.5, 14.),
                (3.5, 1.5),
            ]])
        },
        "edit" => |i| {
            i.lines(&[
                &[
                    (2., 10.5),
                    (11.5, 1.),
                    (15., 4.5),
                    (5.5, 14.),
                    (1.5, 14.5),
                    (2., 10.5),
                ],
                &[(9., 3.5), (12.5, 7.)],
            ])
        },
        "add-file" => |i| {
            i.lines(&[
                &[
                    (7., 14.5),
                    (2.5, 14.5),
                    (2.5, 1.5),
                    (9., 1.5),
                    (13., 5.5),
                    (13., 7.),
                ],
                &[(9., 1.5), (9., 5.5), (13., 5.5)],
                &[(11.5, 8.), (11.5, 15.)],
                &[(8., 11.5), (15., 11.5)],
            ])
        },
        "folder-upload" => |i| {
            i.lines(&[
                &[
                    (7., 13.),
                    (1.5, 13.),
                    (1.5, 3.),
                    (6.5, 3.),
                    (8.5, 5.),
                    (14.5, 5.),
                    (14.5, 7.),
                ],
                &[(8.5, 11.5), (11.5, 8.5), (14.5, 11.5)],
                &[(11.5, 9.), (11.5, 15.)],
            ])
        },
        "add-folder" => |i| {
            i.lines(&[
                &[
                    (7., 13.),
                    (1.5, 13.),
                    (1.5, 3.),
                    (6.5, 3.),
                    (8.5, 5.),
                    (14.5, 5.),
                    (14.5, 7.),
                ],
                &[(11.5, 8.), (11.5, 15.)],
                &[(8., 11.5), (15., 11.5)],
            ])
        },
        _ => |i| {
            for x in [2., 7., 12.] {
                i.rect(x, 7., 2., 2., 1., true);
            }
        },
    };
    icon(
        theme.color(if active { "green" } else { "secondary" }),
        draw,
    )
}
