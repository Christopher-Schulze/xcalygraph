<?php
/**
 * Plugin Name: Shop
 */

add_action( 'init', 'shop_boot' );
add_action( 'rest_api_init', function () {
	register_rest_route( 'shop/v1', '/orders/(?P<id>\d+)', array(
		'methods'             => 'GET',
		'callback'            => 'shop_show_order',
		'permission_callback' => 'shop_can_read',
	) );
} );
add_action( 'wp_ajax_shop_cancel', array( 'Shop_Orders', 'cancel' ) );
add_shortcode( 'shop', 'shop_shortcode' );
wp_schedule_event( time(), 'daily', 'shop_nightly' );
add_action( 'shop_nightly', 'shop_cleanup' );
register_activation_hook( __FILE__, 'shop_install' );
// add_action( 'init', 'shop_old' );

function shop_boot() { do_action( 'shop_ready', 1 ); }
function shop_show_order( $request ) {}
function shop_can_read() { return true; }
function shop_shortcode( $atts ) {}
function shop_cleanup() {}
function shop_install() {}
function shop_old() {}

class Shop_Orders {
	public function __construct() { add_filter( 'shop_ready', [ $this, 'ready' ], 10, 1 ); }
	public static function cancel() {}
	public function ready( $value ) { return $value; }
}
