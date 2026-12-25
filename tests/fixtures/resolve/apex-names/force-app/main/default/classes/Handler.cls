public abstract class Handler {
    public interface Step {
        void beforeInsert(List<SObject> records);
    }
    public void run() {
        if (Trigger.isBefore && Trigger.isInsert) {
            this.beforeInsert();
        }
    }
    protected virtual void beforeInsert() {
    }
    protected abstract String label();
}
