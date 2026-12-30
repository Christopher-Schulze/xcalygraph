package shop;

import java.util.List;

class Uses {
    static class Good { void run() {} }

    static class Bad { void run() {} }

    static class Key<T> {}

    static class Lit<T> {}

    Good to(Class<?> type) { return null; }

    Bad to(Lit<?> type) { return null; }

    Bad bind(Key<?> key, List<?> all) { return null; }

    Good bind(Key<?> key, Lit<?>... all) { return null; }

    void raw() { to((Class) List.class).run(); }

    void array(Key<?> key, List<Lit<?>> all) { bind(key, all.toArray(new Lit[all.size()])).run(); }
}
