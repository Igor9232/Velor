//! Velor's monoline symbols. Each path is authored on a 24 point grid.
//! Curves are flattened only on first use. Isolated move commands are dots.
use egui::{Color32, Painter, Rect, Shape, Stroke, Vec2};
use pdfrust_core::kurbo::{self, BezPath, PathEl};
use std::sync::OnceLock;

struct Symbol(Vec<Vec<Vec2>>);

impl Symbol {
    fn new(source: &str) -> Self {
        let path = BezPath::from_svg(source).expect("invalid built-in icon");
        let mut lines: Vec<Vec<Vec2>> = Vec::new();
        kurbo::flatten(path, 0.12, |el| match el {
            PathEl::MoveTo(p) => lines.push(vec![Vec2::new(p.x as f32, p.y as f32)]),
            PathEl::LineTo(p) => {
                let line = lines.last_mut().unwrap();
                let pt = Vec2::new(p.x as f32, p.y as f32);
                if (*line.last().unwrap() - pt).length() > 0.01 {
                    line.push(pt);
                }
            }
            PathEl::ClosePath => {
                let line = lines.last_mut().unwrap();
                if (line[0] - *line.last().unwrap()).length() > 0.01 {
                    line.push(line[0]);
                } else {
                    *line.last_mut().unwrap() = line[0];
                }
            }
            _ => unreachable!(),
        });
        Self(lines)
    }
}

macro_rules! symbols {
    ($($name:ident => $path:literal,)+) => {
        #[derive(Debug,Clone,Copy,PartialEq,Eq)]
        #[allow(dead_code)]
        pub enum Icon { $($name,)+ }
        impl Icon {
            fn symbol(self)-> &'static Symbol {
                match self { $(Self::$name => {
                    static OUTLINE:OnceLock<Symbol>=OnceLock::new();
                    OUTLINE.get_or_init(||Symbol::new($path))
                },)+ }
            }
        }
        #[cfg(test)]
        #[test]
        fn every_symbol_fits_its_viewbox(){
            for icon in [$(Icon::$name,)+] {
                let paths = &icon.symbol().0;
                assert!(!paths.is_empty());
                for pt in paths.iter().flatten(){
                    assert!(pt.min_elem()>=0.0 && pt.max_elem()<=24.0,"{icon:?} {pt:?}");
                }
            }
        }
    }
}

symbols! {
    Tools => "M3 6H14M19 6H21M3 18H5M10 18H21M16.5 3.5a2.5 2.5 0 1 1 0 5a2.5 2.5 0 1 1 0-5ZM7.5 15.5a2.5 2.5 0 1 1 0 5a2.5 2.5 0 1 1 0-5Z",
    History => "M3 4v5h5M3 9a9.3 9.3 0 1 1 .6 7M12 7v5l3 2",
    Clipboard => "M8 5H6Q4 5 4 7V19Q4 21 6 21H18Q20 21 20 19V7Q20 5 18 5H16M10 3H14Q16 3 16 5Q16 7 14 7H10Q8 7 8 5Q8 3 10 3ZM8 12H16M8 16H13",
    Sidebar => "M5 4H19Q22 4 22 7V17Q22 20 19 20H5Q2 20 2 17V7Q2 4 5 4ZM9 4V20M5.5 8M5.5 12",
    Open => "M3 18L2 6Q2 4 4 4H9L12 7H18Q20 7 20 9M6 11H21Q22 11 22 12L19 19Q18.6 20 17 20H5Q2.6 20 3.3 18Z",
    Folder => "M5 4H9L12 7H19Q22 7 22 10V17Q22 20 19 20H5Q2 20 2 17V7Q2 4 5 4ZM3 10H21",
    Up => "M5 12L12 5L19 12M12 5V20",
    Down => "M5 12L12 19L19 12M12 19V4",
    Left => "M15 5L8 12L15 19",
    Right => "M9 5L16 12L9 19",
    FirstPage => "M6 5V19M18 5L11 12L18 19",
    LastPage => "M18 5V19M6 5L13 12L6 19",
    Minus => "M5 12H19",
    Plus => "M4 12H20M12 4V20",
    FitWidth => "M3 5V19M21 5V19M6 12H18M9 9L6 12L9 15M15 9L18 12L15 15",
    FitPage => "M8 3H4V7M16 3H20V7M8 21H4V17M16 21H20V17M8 7H16V17H8Z",
    FitVisible => "M8 3H3V8M16 3H21V8M3 16V21H8M21 16V21H16M8 12h8",
    More => "M4.5 12M12 12M19.5 12",
    Caret => "M5 9L12 16L19 9",
    ChevronUp => "M5 15L12 8L19 15",
    ChevronDown => "M5 9L12 16L19 9",
    Search => "M10.5 3a7.5 7.5 0 1 1 0 15a7.5 7.5 0 1 1 0-15ZM16 16L21 21",
    Close => "M6 6L18 18M6 18L18 6",
    Rotate => "M20 4V10H14M20 10a8.6 8.6 0 1 0-.8 7",
    RotateCcw => "M4 4V10H10M4 10a8.6 8.6 0 1 1 .8 7",
    Save => "M5 3H16L21 8V19Q21 21 19 21H5Q3 21 3 19V5Q3 3 5 3ZM8 3V9H15V3M7 21V15Q7 14 8 14H16Q17 14 17 15V21",
    Print => "M6 8V3H18V8M6 17H4Q2 17 2 15V10Q2 8 4 8H20Q22 8 22 10V15Q22 17 20 17H18M6 14H18V21H6ZM17 11H18",
    SinglePage => "M7 2.5H17Q19 2.5 19 4.5V19.5Q19 21.5 17 21.5H7Q5 21.5 5 19.5V4.5Q5 2.5 7 2.5Z",
    TwoPages => "M4 5H20Q22 5 22 7V17Q22 19 20 19H4Q2 19 2 17V7Q2 5 4 5ZM12 5V19",
    TwoCover => "M13 2H21V9H13ZM3 12H21V22H3ZM12 12V22",
    Paged => "M6 2V4H18V2M6 8H18V16H6ZM6 22V20H18V22",
    CropMarks => "M2 6H9M6 2V9M22 6H15M18 2V9M6 15V22M2 18H9M15 18H22M18 15V22",
    Undo => "M3 11H14C19 11 21 14 21 19M9 5L3 11L9 17",
    Redo => "M21 11H10C5 11 3 14 3 19M15 5L21 11L15 17",
    List => "M4 5M4 12M4 19M9 5H21M9 12H21M9 19H21",
    Lock => "M7 10V7a5 5 0 0 1 10 0V10M6 10H18Q20 10 20 12V19Q20 21 18 21H6Q4 21 4 19V12Q4 10 6 10ZM12 14V17",
    Pages => "M9 2.5H19Q21 2.5 21 4.5V15Q21 17 19 17H9Q7 17 7 15V4.5Q7 2.5 9 2.5ZM3 7V18Q3 21 6 21H16M11 7H17M11 11H15",
    Bookmark => "M5 21V5Q5 3 7 3H17Q19 3 19 5V21L12 16Z",
    Paperclip => "M9 13L16 6A2.1 2.1 0 0 1 19 9L10 18A4 4 0 0 1 4 12L13 3A6 6 0 0 1 21 12L13 20",
    Tag => "M3 4Q3 3 4 3H12L21 12Q22 13 21 14L14 21Q13 22 12 21L3 12ZM8 8",
    Layers => "M2 7L12 2L22 7L12 12ZM2 12L12 17L22 12M2 17L12 22L22 17",
    Signature => "M2 17C9 13 14 4 10 3C6 2 4 21 10 17L14 13Q14 19 18 15L22 15M3 21H21",
    Comment => "M6 3H18Q22 3 22 7V14Q22 18 18 18H11L5 22V18Q2 17 2 14V7Q2 3 6 3ZM7 8H17M7 12H13",
    Sun => "M12 7a5 5 0 1 1 0 10a5 5 0 1 1 0-10ZM12 2V3.5M12 20.5V22M2 12H3.5M20.5 12H22M5 5L6 6M18 18L19 19M5 19L6 18M18 6L19 5",
    Moon => "M20.5 15C18 21 9 23 4.5 17C0.5 11 4.5 4 10 3C7 10 13.5 17 20.5 15ZM17 3V9M14 6H20",
    Settings => "M10 2H14L15 5L17 6L20 5.7L22 9L20 11V13L22 15L20 18.3L17 18L15 19L14 22H10L9 19L7 18L4 18.3L2 15L4 13V11L2 9L4 5.7L7 6L9 5ZM12 8.5a3.5 3.5 0 1 1 0 7a3.5 3.5 0 1 1 0-7Z",
    Command => "M9 9H6A3 3 0 1 1 9 6V18A3 3 0 1 1 6 15H18A3 3 0 1 1 15 18V6A3 3 0 1 1 18 9Z",
    Hand => "M7 13V6A1.7 1.7 0 0 1 10.4 6V11M10.4 7V4A1.7 1.7 0 0 1 13.8 4V11M13.8 6A1.7 1.7 0 0 1 17.2 6V12M17.2 8A1.7 1.7 0 0 1 20.6 8V15C20.6 22 11 24 7 19L2.8 13A1.8 1.8 0 0 1 5.5 11Z",
    SelectCursor => "M4 3L21 13L14 14.5L11 21Z",
    EditText => "M4 3H16M4 8H12M4 13H8M4 18H6M10 20L11 16L19 8Q20.5 6.5 22 9L22 11L14 19ZM17 10L20 13",
    AddText => "M3 7V4H17V7M10 4V20M6 20H12M15 15H22M18.5 11.5V18.5",
    AddImage => "M21 11V18Q21 21 18 21H6Q3 21 3 18V6Q3 3 6 3H13M3 17L8 12L12 16L15 13L21 19M8.5 8M18.5 2V9M15 5.5H22",
    Trash => "M3 6H21M9 6V3H15V6M5 6L6 19Q6 21 8 21H16Q18 21 18 19L19 6M10 10V17M14 10V17",
    BringForward => "M3 3H15V15H3ZM18 9H21V21H9V18",
    SendBackward => "M9 9H21V21H9ZM6 15H3V3H15V6",
    ReplaceImage => "M3 11V6Q3 3 6 3H19L16 6M21 13V18Q21 21 18 21H5L8 18M8 14L12 10L16 14",
    ExtractImage => "M11 3H6Q3 3 3 6V18Q3 21 6 21H18Q21 21 21 18V13M17 3H21V7M21 3L12 12M3 16L7 12L14 19",
    Organize => "M3 3H10V10H3ZM14 3H21V10H14ZM3 14H10V21H3ZM14 14H21V21H14Z",
    Merge => "M4 20V17C4 10 12 14 12 7V3M20 20V17C20 10 12 14 12 7M7 8L12 3L17 8",
    Split => "M12 21V16C12 10 5 14 5 7V3M12 16C12 10 19 14 19 7V3M2 6L5 3L8 6M16 6L19 3L22 6",
    Crop => "M6 2V16Q6 18 8 18H22M2 6H16Q18 6 18 8V22",
    Watermark => "M12 2C10 6 5 10 5 14A7 7 0 0 0 19 14C19 10 14 6 12 2ZM9 14Q9 17 12 17",
    BlankPage => "M14 2H6Q4 2 4 4V20Q4 22 6 22H18Q20 22 20 20V8ZM14 2V7Q14 8 15 8H20M9 14H15M12 11V17",
    Compare => "M12 2V22M8 5H4Q2 5 2 7V17Q2 19 4 19H8M16 5H20Q22 5 22 7V17Q22 19 20 19H16M6 9H8M6 13H8M16 9H18M16 13H18",
    Ocr => "M3 8V4H7M17 4H21V8M3 16V20H7M17 20H21V16M8 16L12 8L16 16M10 13H14",
    Shield => "M12 2Q16 5 21 5C21 14 19 19 12 22C5 19 3 14 3 5Q8 5 12 2ZM8 12L11 15L16 10",
    Redact => "M3 4H18M3 9H12M3 14H21V20H3ZM4 17H20",
    Compress => "M3 9H9V3M3 3L9 9M21 9H15V3M21 3L15 9M3 15H9V21M3 21L9 15M21 15H15V21M21 21L15 15",
    Form => "M5 3H19Q21 3 21 5V19Q21 21 19 21H5Q3 21 3 19V5Q3 3 5 3ZM6 9L8 11L11 7M14 9H18M7 16H17",
    BookOpen => "M12 6Q8 3 2 4V19Q8 18 12 21Q16 18 22 19V4Q16 3 12 6V21",
    Marquee => "M3 7V3H7M17 3H21V7M3 17V21H7M21 17V21H17M8 12H16M12 8V16",
    Loupe => "M10 3a7 7 0 1 1 0 14a7 7 0 1 1 0-14ZM15 15L21 21M7 10H13M10 7V13",
    Snapshot => "M4 7H7L9 4H15L17 7H20Q22 7 22 9V18Q22 20 20 20H4Q2 20 2 18V9Q2 7 4 7ZM12 10a3.5 3.5 0 1 1 0 7a3.5 3.5 0 1 1 0-7Z",
    Speaker => "M3 9H7L13 4V20L7 15H3ZM16 9Q19 12 16 15M19 6Q25 12 19 18",
    FileDoc => "M14 2H6Q4 2 4 4V20Q4 22 6 22H18Q20 22 20 20V8ZM14 2V7Q14 8 15 8H20M8 12H16M8 16H13",
    Eye => "M2 12Q12 -4 22 12Q12 28 2 12ZM12 9a3 3 0 1 1 0 6a3 3 0 1 1 0-6Z",
    Info => "M12 2.5a9.5 9.5 0 1 1 0 19a9.5 9.5 0 1 1 0-19ZM12 11V16M12 7.5",
    Export => "M12 15V3M7 8L12 3L17 8M3 14V18Q3 21 6 21H18Q21 21 21 18V14",
    Check => "M4 12L10 18L20 6",
    Link => "M9 14L15 8M9 9L13 5C19 -1 26 7 19 13L17 15M15 15L11 19C5 25 -2 17 5 11L7 9",
    Pen => "M4 16L16 4Q18 2 20 4Q22 6 20 8L8 20L3 21ZM14 6L18 10M5 15L9 19",
    Marker => "M4 17L12 9L16 13L9 20H4ZM12 9L18 3Q19 2 20 3L22 5Q23 6 22 7L16 13",
    Underline => "M5 3V10a7 7 0 0 0 14 0V3M5 21H19",
    Strike => "M17 6Q15 3 11 3C5 3 4 10 10 11M14 13C20 14 19 21 12 21Q7 21 5 18M3 12H21",
    Wavy => "M6 4V10A6 6 0 0 0 18 10V4M3 20Q5 17 7 20T11 20T15 20T19 20T23 20",
    Replace => "M3 7H20L16 3M21 17H4L8 21",
    Sticky => "M6 3H18Q21 3 21 6V14L14 21H6Q3 21 3 18V6Q3 3 6 3ZM21 14H16Q14 14 14 16V21M7 8H17M7 12H11",
    Ink => "M3 16C18 -7 18 0 8 13C2 21 5 24 14 15C18 11 13 19 18 19L22 17",
    BoxText => "M5 3H19Q21 3 21 5V19Q21 21 19 21H5Q3 21 3 19V5Q3 3 5 3ZM8 9V8H16V9M12 8V16M10 16H14",
    Type => "M4 7V4H20V7M12 4V20M8 20H16",
    Callout => "M5 15H20Q22 15 22 13V5Q22 3 20 3H5Q3 3 3 5V13Q3 15 5 15ZM10 15L5 21H2M7 7H17M7 11H13",
    Line => "M4 20L20 4",
    Arrow => "M4 20L20 4M9 4H20V15",
    Box => "M5 5H19Q21 5 21 7V17Q21 19 19 19H5Q3 19 3 17V7Q3 5 5 5Z",
    Ellipse => "M12 5a10 7 0 1 1 0 14a10 7 0 1 1 0-14Z",
    Polygon => "M12 2L22 10L18 21H6L2 10Z",
    Polyline => "M2 19L8 5L15 17L22 4",
    Cloud => "M7 19C1 19 0 11 5 10C4 3 14 1 16 8C23 6 25 19 17 19Z",
    Stamp => "M4 21H20M3 17Q3 12 8 12H10C10 9 8 8 8 6a4 4 0 1 1 8 0C16 8 14 9 14 12H16Q21 12 21 17Z",
    Distance => "M3 9V15M21 9V15M3 12H21M6 9L3 12L6 15M18 9L21 12L18 15",
    Perimeter => "M3 3H21V21H3ZM7 3V7M12 3V6M17 3V7M3 12H7M3 17H6",
    Area => "M4 4H20V20H4ZM4 11L11 4M4 18L18 4M9 20L20 9M16 20L20 16",
    Menu => "M3 5H21M3 12H16M3 19H21",
    Keyboard => "M4 5H20Q22 5 22 7V17Q22 19 20 19H4Q2 19 2 17V7Q2 5 4 5ZM6 9M10 9M14 9M18 9M6 12M10 12M14 12M18 12M8 15.5H16",
    Expand => "M3 9V4H8M16 4H21V9M3 15V20H8M16 20H21V15",
}

pub fn paint(p: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let scale = rect.width().min(rect.height()) / 24.;
    let origin = rect.center() - Vec2::splat(12. * scale);
    let width = (1.78 * scale).max(1.15);
    let stroke = Stroke::new(width, color);
    for line in &icon.symbol().0 {
        if line.len() == 1 {
            let r = if icon == Icon::More { 1.95 } else { 1.38 };
            p.circle_filled(origin + line[0] * scale, (r * scale).max(0.9), color);
            continue;
        }
        let mut pts: Vec<_> = line.iter().map(|pt| origin + *pt * scale).collect();
        if pts.first() == pts.last() {
            pts.pop();
            p.add(Shape::closed_line(pts, stroke));
        } else {
            for end in [pts[0], pts[pts.len() - 1]] {
                p.circle_filled(end, width * 0.49, color);
            }
            p.add(Shape::line(pts, stroke));
        }
    }
}
