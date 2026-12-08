public final class HeapFixture {
    static final class Payload {
        final byte[] bytes = {11, 22, 33, 44, 55};
    }

    static class Parent {
        Object inherited;
    }

    static final class Marker extends Parent {
        final Payload shared;
        final int secret = 93847;

        Marker(Payload shared) { this.shared = shared; }
    }

    static Marker[] retained;

    public static void main(String[] args) {
        Payload only = new Payload();
        Marker first = new Marker(only);
        Marker second = new Marker(only);
        first.inherited = second;
        retained = new Marker[] {null, first, null, second, first, null};
        System.out.println("Two Markers share one Payload. The typed array has length six.");
    }
}
