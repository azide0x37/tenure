public final class Capture {
    static final class Node { Object value; Node next; }
    static final Node head = new Node();
    public static void main(String[] args) throws Exception {
        head.next = new Node();
        head.value = new byte[] {11, 22, 33, 44, 55};
        head.next.value = head.value;
        Thread worker = new Thread(Capture::waitHere, "offline-fixture-worker");
        worker.setDaemon(true);
        worker.start();
        Thread.sleep(100);
        try { Object large = new byte[Integer.MAX_VALUE - 64]; System.out.println(large); }
        catch (OutOfMemoryError expected) { System.out.println("Captured the test event"); }
    }
    static void waitHere() {
        synchronized (head) {
            try { head.wait(); } catch (InterruptedException ignored) { Thread.currentThread().interrupt(); }
        }
    }
}
