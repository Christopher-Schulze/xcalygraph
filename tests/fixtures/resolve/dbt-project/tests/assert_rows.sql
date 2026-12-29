select * from {{ ref('orders_history') }} where id is null
