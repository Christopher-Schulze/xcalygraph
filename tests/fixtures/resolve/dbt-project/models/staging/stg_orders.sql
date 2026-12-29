-- {# ref('nothing') #}
with source as (
    select * from {{ source('raw', 'orders') }}
)
select id, {{ cents('amount') }} as amount, {{ shop.cents('tax') }} as tax
from source
where day > '{{ env_var('START_DAY', '2026-01-01') }}'
