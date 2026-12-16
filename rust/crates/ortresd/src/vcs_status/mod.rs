//! Git status served by ortresd. Step 3 of moving `VcsStatusBroadcaster` here: the
//! local status reader, which the status stream will call once it exists.

pub mod local;
