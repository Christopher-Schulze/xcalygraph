public class CloseJob implements Queueable, Database.AllowsCallouts {
    public void execute(QueueableContext context) {
        ShelfService.add();
    }
}
