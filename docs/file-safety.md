# File operations and disk measurements

## File safety

- Trash confirmation requires `y`. Enter, Esc and `n` cancel. If the system Trash is unavailable, the operation fails. Wims protects the current folder, the starting folder and its ancestors.
- Copies and moves refuse existing destinations. Each copy is staged until complete. Cancellation is cooperative and leaves already completed items in place. Wait for a pending file change to finish or cancel it before quitting.
- Rename, copy and move use the native no-overwrite rename operation on macOS, Linux and Windows. Wims stops on conflicts and leaves unfinished cut items on the clipboard.
- Copies preserve regular file contents and permissions, and replicate symbolic links on Unix. Extended attributes, ACLs and hard-link relationships are not preserved. Special files are unsupported.

## Moving between volumes

Cut with `x` and paste with `p`. When the OS reports that a rename would cross volumes, Wims displays the destination and asks for confirmation. **Enter or Esc cancels. Press m to move** the remaining items using verified copies for cross-volume transfers.

For each cross-volume item Wims stages the copy on the destination volume, flushes file data, compares file contents byte for byte, and checks directory entries and symbolic link targets. It publishes the verified copy without replacing anything. Wims rechecks both trees before sending the source to system Trash. There is no permanent deletion fallback.

If a move stops after publication, check both locations before retrying. Wims keeps the published destination. The source may still be in its original location or in Trash. A multi-item move commits each item separately. The process cannot atomically lock two filesystems against outside changes.

## Reading disk results

Recursive analysis includes dotfiles even when hidden in Files. It skips symbolic links. **Size** is the logical file length. **On disk** estimates allocated file data from the filesystem. Use `i` to see both in a narrow terminal. A sparse file may have a much smaller allocation. Folder allocation totals count hard-linked data once within each subtree, so adding individual rows may exceed the parent total. Shared extents between distinct cloned files can still be counted more than once. Directory metadata is excluded. A dash means no estimate is available.

Duplicate detection groups candidates by size and content hash and counts each Unix file identity once. The estimate shows extra content. Before sending a duplicate to Trash, Wims rechecks the selected and retained paths and compares their contents byte for byte.
