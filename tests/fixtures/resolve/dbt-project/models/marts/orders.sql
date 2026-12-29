{{ config(materialized='table') }}

with orders as (
    select * from {{ ref('stg_orders') }}
),
items as (
    select * from {{ ref('shop', 'stg_items') }}
)
select * from orders join items using (id)
