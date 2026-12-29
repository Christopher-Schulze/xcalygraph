def model(dbt, session):
    rows = dbt.ref("orders")
    raw = dbt.source("raw", "orders")
    return rows
