{% snapshot orders_history %}
select * from {{ ref('orders') }}
{% endsnapshot %}
