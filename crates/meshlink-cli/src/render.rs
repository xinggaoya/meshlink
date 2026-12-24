//! 终端输出：宽度感知的表格。
//!
//! 中文是全角字符（占两列），按字节数或字符数对齐都会错位，
//! 所以这里一律按**显示宽度**算列宽。

/// 单个字符的显示宽度（列数）。
fn char_width(c: char) -> usize {
    match c {
        // CJK 统一表意文字、扩展 A、兼容表意文字
        '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}' | '\u{F900}'..='\u{FAFF}' => 2,
        // 日文假名、韩文谚文
        '\u{3040}'..='\u{30FF}' | '\u{AC00}'..='\u{D7A3}' => 2,
        // 全角 ASCII、CJK 标点
        '\u{FF01}'..='\u{FF60}' | '\u{FFE0}'..='\u{FFE6}' | '\u{3000}'..='\u{303F}' => 2,
        // 常见 emoji 与符号
        '\u{1F300}'..='\u{1FAFF}' | '\u{2600}'..='\u{27BF}' => 2,
        _ => 1,
    }
}

/// 文本的显示宽度（列数）。
pub fn display_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

/// 按显示宽度在右侧补空格。
pub fn pad_right(text: &str, width: usize) -> String {
    let pad = width.saturating_sub(display_width(text));
    format!("{text}{}", " ".repeat(pad))
}

/// 一行表格：各列之间空两格（行尾不留空格）。
fn join_row(cells: &[String]) -> String {
    let mut line = cells.join("  ");
    line.truncate(line.trim_end().len());
    line.push('\n');
    line
}

/// 简单表格：表头 + 分隔线 + 数据行。
pub struct Table {
    /// 表头。
    headers: Vec<String>,
    /// 数据行。
    rows: Vec<Vec<String>>,
}

impl Table {
    /// 新建一张表。
    pub fn new(headers: &[&str]) -> Self {
        Self {
            headers: headers.iter().map(|header| header.to_string()).collect(),
            rows: Vec::new(),
        }
    }

    /// 加一行（列数不足补空串，多余的忽略）。
    pub fn push(&mut self, cells: Vec<String>) {
        self.rows.push(cells);
    }

    /// 渲染成多行文本（每行以 `\n` 结尾）。
    pub fn render(&self) -> String {
        let columns = self.headers.len();
        let mut widths: Vec<usize> = self
            .headers
            .iter()
            .map(|header| display_width(header))
            .collect();
        for row in &self.rows {
            for (index, cell) in row.iter().enumerate().take(columns) {
                widths[index] = widths[index].max(display_width(cell));
            }
        }

        let mut out = String::new();
        let header: Vec<String> = self
            .headers
            .iter()
            .enumerate()
            .map(|(index, text)| pad_right(text, widths[index]))
            .collect();
        out.push_str(&join_row(&header));

        let rule: Vec<String> = widths.iter().map(|width| "─".repeat(*width)).collect();
        out.push_str(&join_row(&rule));

        for row in &self.rows {
            let cells: Vec<String> = (0..columns)
                .map(|index| {
                    pad_right(
                        row.get(index).map(String::as_str).unwrap_or_default(),
                        widths[index],
                    )
                })
                .collect();
            out.push_str(&join_row(&cells));
        }
        out
    }
}
