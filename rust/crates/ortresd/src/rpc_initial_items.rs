#![allow(dead_code)]
use futures::Stream;

/// `rpcInitialItems`: emit the initial snapshot once, then end.
pub fn rpc_initial_items<A>(items: Vec<A>) -> impl Stream<Item = A> {
    futures::stream::iter(items)
}

#[cfg(test)]
mod tests {
    use futures::StreamExt;
    use pretty_assertions::assert_eq;

    use super::*;

    #[tokio::test]
    async fn yields_the_initial_items_once() {
        let mut stream = rpc_initial_items(vec![1, 2, 3]);
        let mut items = Vec::new();
        while let Some(item) = stream.next().await {
            items.push(item);
        }
        assert_eq!(items, vec![1, 2, 3]);
        assert_eq!(stream.next().await, None);
    }

    #[tokio::test]
    async fn yields_nothing_for_an_empty_snapshot() {
        let mut stream = rpc_initial_items(Vec::<u8>::new());
        assert_eq!(stream.next().await, None);
    }
}
