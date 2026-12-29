{% macro cents(column) -%}
    {{ return(adapter.dispatch('cents')(column)) }}
{%- endmacro %}

{% macro default__cents(column) %}
    ({{ column }} / 100)
{% endmacro %}

{% macro postgres__cents(column) %}
    ({{ column }}::numeric / 100)
{% endmacro %}

{% macro totals_of(relation, lookup, extra='stg_orders') %}
    select * from {{ ref(relation) }}
{% endmacro %}
