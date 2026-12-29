//! Read the generated inlines of an existing Noesis TextBlock. Calling
//! GetInlines would create a collection and could populate an empty one.
use super::{Error, Result, UI_TOOLTIP_BYTES, Ui, items, require};
use gatekit_sdk::inapi::UiItemScope;
use std::mem::transmute;

const MAX_INLINES: usize = 256;
const MAX_DEPTH: usize = 12;

fn children(ui: &Ui, collection: usize) -> Result<Vec<usize>> {
    if collection == 0 {
        return Ok(Vec::new());
    }
    // ck:1395–1397. Both EnsureInlines paths install this concrete UICollection<Inline>
    // table over BaseUICollection. Check the count interface separately.
    let table = ui.peer(0x5332e10, 0x531e070);
    require(
        ui.word(collection, 0)? == table
            && ui.word(collection, 0x10)? == table + 0x70
            && ui.word(collection, 0x38)? == table + 0x170,
    )?;
    items::order(collection, UiItemScope::Source)
}

enum Fragment {
    Text(String),
    Span(Vec<usize>),
}

fn join(roots: Vec<usize>, mut read: impl FnMut(usize) -> Result<Fragment>) -> Result<String> {
    let mut text = String::new();
    let mut pending = Vec::new();
    let mut remaining = MAX_INLINES;
    let mut add = |pending: &mut Vec<_>, children: Vec<usize>, depth: usize| {
        if depth > MAX_DEPTH {
            return Err(Error::Capacity);
        }
        remaining = remaining
            .checked_sub(children.len())
            .ok_or(Error::Capacity)?;
        pending.extend(children.into_iter().rev().map(|child| (child, depth)));
        Ok(())
    };
    add(&mut pending, roots, 0)?;
    while let Some((node, depth)) = pending.pop() {
        require(node != 0)?;
        match read(node)? {
            Fragment::Text(s) => {
                if s.len() > UI_TOOLTIP_BYTES - text.len() {
                    return Err(Error::Capacity);
                }
                text.push_str(&s);
            }
            Fragment::Span(nodes) => add(&mut pending, nodes, depth + 1)?,
        }
    }
    Ok(text)
}

// SAFETY: the caller owns the live TextBlock under the predicate lock.
// Only dereference components reached via current inline collections.
pub(super) unsafe fn read(ui: &Ui, block: usize) -> Result<String> {
    let roots = children(ui, ui.word(block, 0x278)?)?;
    join(roots, |node| unsafe {
        match ui.class_name(node)?.as_str() {
            "Run" => {
                // ck:901. Run::GetText returns a borrowed string.
                let get: unsafe extern "C" fn(usize) -> *const u8 =
                    transmute(ui.peer(0x466e290, 0x4653e70));
                Ok(Fragment::Text(Ui::copy_text(get(node), UI_TOOLTIP_BYTES)?))
            }
            // ck:1394,1396,1398. The generated description nests ls.LSSpan in Span.
            "Span" | "ls.LSSpan" => Ok(Fragment::Span(children(ui, ui.word(node, 0x288)?)?)),
            "LineBreak" => Ok(Fragment::Text("\n".into())),
            _ => Err(Error::Unavailable),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_keep_their_position_and_run_whitespace() {
        let actual = join(vec![1, 2, 3], |n| {
            Ok(match n {
                1 => Fragment::Text("A ".into()),
                2 => Fragment::Span(vec![4, 5]),
                3 => Fragment::Text("!".into()),
                4 => Fragment::Span(vec![6]),
                5 => Fragment::Text(" word".into()),
                6 => Fragment::Text("nested".into()),
                _ => unreachable!(),
            })
        })
        .unwrap();
        assert_eq!(actual, "A nested word!");
    }

    #[test]
    fn invalid_inline_trees_never_return_partial_sentences() {
        assert_eq!(
            join(vec![1], |n| Ok(Fragment::Span(vec![n]))),
            Err(Error::Capacity)
        );
        assert_eq!(
            join(vec![1; MAX_INLINES + 1], |_| unreachable!()),
            Err(Error::Capacity)
        );
        assert_eq!(
            join(vec![1, 0], |_| Ok(Fragment::Text("start".into()))),
            Err(Error::Unavailable)
        );
    }
}
