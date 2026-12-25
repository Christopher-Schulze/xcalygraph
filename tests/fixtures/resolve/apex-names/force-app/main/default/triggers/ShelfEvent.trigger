trigger ShelfEvent on Shelf__e (after insert) {
    for (Shelf__e event : Trigger.new) {
        Desk.unsure(null);
    }
}
