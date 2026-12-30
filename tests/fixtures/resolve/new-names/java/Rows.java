package rows;

import java.util.List;

class Row { void run() {} }
class Fox { void run() {} Row row() { return null; } }

class Holder {
    private Row row;

    void field() { row.run(); }
    void valued(Fox fox) { var row = fox.row(); row.run(); }
    void unknown(List<Object> all) { var row = all.get(0); row.run(); }
    void tested(Object o) { if (o instanceof Fox row) { row.run(); } }
    void behind(Object o) { if (o instanceof Fox row) { return; } row.run(); }
}
